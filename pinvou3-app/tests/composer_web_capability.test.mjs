// Composer thinking-depth edit vs the Web capability combination
// (PR #1014 review round-16 P2): a Web session advertises
// `sessionModelSwitch: true` (set_session_model) but `modelManagement:
// false` — the session can SWITCH models but can never SAVE one. The
// composer's thinking-depth controls ride the save_model command through
// bridge.models.saveModel, so offering them on Web used to end in the
// untagged generic fallback ("Failed to save thinking depth. Please try
// again") — retry advice that can never succeed in that session. The fix
// gates the EDIT on the same `modelManagement` capability the settings
// editor uses and explains that the change needs the desktop app, while
// model switching stays untouched.
//
// The suite renders the SHIPPED ComposerModelSelector JSX (extracted
// verbatim from composer-shared.jsx, the same extract-and-execute doctrine
// as composer_effort_refusal_visibility) through Vite SSR, with the REAL
// shipped ReasoningTierPicker (local-server-tiers.jsx) and the capability
// values read from the SHIPPED web platform declaration:
//   - Web combination  → tier pills disabled + desktop-only hint; the
//     switch trigger and the model rows stay enabled; no "manage models"
//     row; the extracted save path never calls saveModel;
//   - desktop defaults → tier pills enabled, no hint, save path calls
//     saveModel (behavior unchanged on desktop);
//   - all three locales render their own hint copy (no English fallback).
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
const bootstrapPath = path.join(appRoot, 'src', 'platform', 'web', 'bootstrap.js');

// The actual Web capability combination (round-1014 review: "test the
// actual Web capability combination") — pinned here so a capability flip
// in the web adapter re-runs this suite against the new reality instead of
// silently drifting.
const bootstrapSource = fs.readFileSync(bootstrapPath, 'utf8').replace(/\r\n/g, '\n');
assert.match(
  bootstrapSource,
  /WEB_CAPABILITIES\s*=\s*\{[\s\S]*?sessionModelSwitch:\s*true,/,
  'the shipped web platform must allow session model switching (set_session_model)',
);
assert.match(
  bootstrapSource,
  /WEB_CAPABILITIES\s*=\s*\{[\s\S]*?modelManagement:\s*false,/,
  'the shipped web platform must not allow saving models (modelManagement: false)',
);
const WEB_CAPABILITIES_SHIPPED = ['sessionModelSwitch'];
const DESKTOP_CAPABILITIES = ['sessionModelSwitch', 'modelManagement'];

// Static i18n imports must run BEFORE globalThis.window exists (see
// composer_effort_refusal_visibility's window stub note).
const hadWindow = Object.prototype.hasOwnProperty.call(globalThis, 'window');

const fixturePath = path.join(os.tmpdir(), `pinvou-composer-web-capability-${process.pid}-${Date.now()}.jsx`);
const tiersFixturePath = path.join(os.tmpdir(), `pinvou-tiers-web-capability-${process.pid}-${Date.now()}.jsx`);
const tiersModulePath = path.join(appRoot, 'src', 'features', 'settings', 'local-server-tiers.jsx');

/** Extract the shipped component; the REAL tier picker rides in via globalThis. */
function buildComposerFixture() {
  const source = fs.readFileSync(composerSharedPath, 'utf8').replace(/\r\n/g, '\n');
  const startMarker = 'const ComposerModelSelector = ({';
  const start = source.indexOf(startMarker);
  assert.ok(start >= 0, 'ComposerModelSelector must stay extractable');
  const endBoundary = source.indexOf('// 产物 HTML 预览', start);
  assert.ok(endBoundary > start, 'the component end boundary comment must stay in place');
  const end = source.lastIndexOf('};', endBoundary);
  assert.ok(end > start, 'ComposerModelSelector must close before the end boundary');
  const sliced = source.slice(start, end + 2);

  // Stub scope mirrors composer_effort_refusal_visibility: everything NOT
  // under test is a double; the capability gate (`can`), the component's
  // own JSX and the popover wiring are the shipped code.
  const stubs = [
    'const useState = (initial) => {',
    '  const queue = globalThis.__PINVOU_FIXTURE_HOOK_QUEUE__;',
    "  if (!queue || !queue.length) throw new Error('fixture useState queue exhausted');",
    '  return queue.shift();',
    '};',
    'const useRef = (initial) => ({ current: initial });',
    'const useEffect = () => {};',
    'const can = (capability) => globalThis.__PINVOU_FIXTURE_CAPABILITIES__.includes(capability);',
    'const bridge = { available: true, models: {}, interaction: {} };',
    'const ComposerPopover = ({ open, children }) => (open ? <div data-testid="fixture-popover">{children}</div> : null);',
    'const ReasoningTierPicker = globalThis.__PINVOU_FIXTURE_REAL_TIER_PICKER__;',
    'const Cpu = () => null;',
    'const ChevronDown = () => null;',
    'const Check = () => null;',
    'const Plus = () => null;',
    'const Users = () => null;',
    'const useModelReasoningTierState = () => globalThis.__PINVOU_FIXTURE_TIER_STATE__;',
    'const visibleUserModels = (models) => (models || []).filter((m) => m && m.id);',
    'const groupModelsForSelector = (models) => ({ preset: [], custom: models });',
    "const selectorMainLabel = (m) => (m && (m.model || m.id)) || '';",
    "const selectorSubLabel = (m) => (m && m.base_url) || '';",
    'const normalizeStoredReasoningEffort = (_m, stored) => stored || null;',
    "const parseSaveRefusal = () => ({ code: null, message: '' });",
    'const refusalCopyFor = () => null;',
  ].join('\n');
  fs.writeFileSync(
    fixturePath,
    `const React = globalThis.__PINVOU_FIXTURE_REACT__;\n${stubs}\n\n${sliced}\n\nexport { ComposerModelSelector };\n`,
  );
}

/** Extract the shipped ReasoningTierPicker verbatim (trailing export of its module). */
function buildTiersFixture() {
  const source = fs.readFileSync(tiersModulePath, 'utf8').replace(/\r\n/g, '\n');
  const start = source.indexOf('export function ReasoningTierPicker(');
  assert.ok(start >= 0, 'ReasoningTierPicker must stay extractable');
  const sliced = source.slice(start).trimEnd();
  assert.ok(sliced.includes('variant === \'form\''), 'the shipped picker body must be intact');
  fs.writeFileSync(
    tiersFixturePath,
    `const React = globalThis.__PINVOU_FIXTURE_REACT__;\n${sliced}\n`,
  );
}

buildComposerFixture();
buildTiersFixture();

globalThis.window = globalThis.window || { TauriBridge: undefined };
globalThis.__PINVOU_FIXTURE_REACT__ = React;
const vite = await createServer({
  configFile: false,
  root: fileURLToPath(new URL('..', import.meta.url)),
  logLevel: 'error',
  esbuild: { jsx: 'transform', jsxFactory: 'React.createElement' },
  server: { middlewareMode: true, watch: null },
  optimizeDeps: { noDiscovery: true },
});
// The REAL shipped tier picker (verbatim slice): the disabled wiring under
// test lives there — a stub would prove nothing.
const tiersModule = await vite.ssrLoadModule(tiersFixturePath);
assert.equal(typeof tiersModule.ReasoningTierPicker, 'function', 'the shipped ReasoningTierPicker fixture must export the component');
globalThis.__PINVOU_FIXTURE_REAL_TIER_PICKER__ = tiersModule.ReasoningTierPicker;
const { ComposerModelSelector } = await vite.ssrLoadModule(fixturePath);

after(async () => {
  await vite.close();
  fs.rmSync(fixturePath, { force: true });
  fs.rmSync(tiersFixturePath, { force: true });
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
const MODEL = { id: 'model-a', model: 'gpt-x', base_url: 'http://127.0.0.1:8000/v1', preset: 'openai_compatible' };

/** Render the shipped selector under the given capability set. */
function renderSelector({ capabilities, locale = 'en' }) {
  globalThis.__PINVOU_FIXTURE_HOOK_QUEUE__ = [
    [true, noop], // open — popover rendered
    [false, noop], // multiAgentBusy
    [false, noop], // multiAgentRevealing
    ['', noop], // effortSaveError
  ];
  globalThis.__PINVOU_FIXTURE_TIER_STATE__ = TIER_STATE;
  globalThis.__PINVOU_FIXTURE_CAPABILITIES__ = capabilities;
  const t = dict[locale];
  return {
    markup: renderToStaticMarkup(React.createElement(ComposerModelSelector, {
      t,
      multiAgentAvailable: false,
      bs: {
        savedModels: [MODEL],
        activeSessionId: 'session-1',
        activeModelId: MODEL.id,
        currentSessionModelId: MODEL.id,
        busy: false,
      },
    })),
    t,
  };
}

const buttonSegmentsOf = (markup) => markup.split('<button').slice(1).map((segment) => segment.split('</button>')[0]);
// renderToStaticMarkup emits a disabled button as `disabled=""`; the bare
// word would false-positive on Tailwind class names (disabled:opacity-50).
const isDisabledButton = (segment) => segment.includes('disabled=""');
const tierSegmentsOf = (markup) => buttonSegmentsOf(markup).filter(
  (segment) => ['>Off', '>Low', '>Medium', '>High'].some((label) => segment.endsWith(label) || segment.includes(`${label}<`)),
);

test('the shipped web platform really is switch-yes / save-no', () => {
  assert.deepEqual(WEB_CAPABILITIES_SHIPPED, ['sessionModelSwitch']);
  assert.ok(DESKTOP_CAPABILITIES.includes('modelManagement'));
});

test('the web combination disables the thinking-depth edit and explains it needs the desktop app', () => {
  const { markup, t } = renderSelector({ capabilities: WEB_CAPABILITIES_SHIPPED });
  assert.ok(markup.includes('data-testid="fixture-popover"'), 'the popover must render for the scenario');
  assert.ok(
    markup.includes(t.thinkingDepthDesktopOnly),
    `the desktop-only explanation must render on web (${t.thinkingDepthDesktopOnly})`,
  );
  const tierSegments = tierSegmentsOf(markup);
  assert.ok(tierSegments.length >= 4, `the four tier pills must render (${tierSegments.length} found)`);
  for (const segment of tierSegments) {
    assert.ok(
      isDisabledButton(segment),
      `every tier pill must be disabled on web: ${segment.slice(0, 120)}`,
    );
  }
  assert.ok(
    !markup.includes(t.manageModels),
    'the manage-models row must stay hidden on web (modelManagement false)',
  );
  // Preserved capability: model switching stays fully available.
  const triggerSegments = buttonSegmentsOf(markup).filter((segment) => segment.includes('composer-model-selector'));
  assert.ok(triggerSegments.length === 1, 'the switch trigger must render exactly once');
  assert.ok(
    !isDisabledButton(triggerSegments[0]),
    'the switch trigger must stay enabled on web (sessionModelSwitch true, not busy)',
  );
  const rowSegments = buttonSegmentsOf(markup).filter((segment) => segment.includes(MODEL.model));
  assert.ok(rowSegments.length >= 1, 'the model row must render');
  for (const segment of rowSegments) {
    assert.ok(
      !isDisabledButton(segment),
      `model rows must stay switchable on web: ${segment.slice(0, 120)}`,
    );
  }
});

test('the desktop defaults keep the thinking-depth edit enabled without the hint', () => {
  const { markup, t } = renderSelector({ capabilities: DESKTOP_CAPABILITIES });
  assert.ok(
    markup.includes(t.thinkingDepth),
    'the thinking-depth section must render on desktop',
  );
  assert.ok(
    !markup.includes(t.thinkingDepthDesktopOnly),
    'the desktop-only hint must not render where saving models is allowed',
  );
  const tierSegments = tierSegmentsOf(markup);
  assert.ok(tierSegments.length >= 4, `the four tier pills must render (${tierSegments.length} found)`);
  for (const segment of tierSegments) {
    assert.ok(
      !isDisabledButton(segment),
      `tier pills must stay enabled on desktop: ${segment.slice(0, 120)}`,
    );
  }
  assert.ok(
    markup.includes(t.manageModels),
    'the manage-models row must render on desktop (modelManagement true)',
  );
});

test('the desktop-only hint is translated in all three locales', () => {
  for (const locale of ['en', 'zh', 'ja']) {
    const { markup, t } = renderSelector({ capabilities: WEB_CAPABILITIES_SHIPPED, locale });
    const copy = t.thinkingDepthDesktopOnly;
    assert.ok(typeof copy === 'string' && copy.trim().length > 0, `${locale} must carry thinkingDepthDesktopOnly`);
    assert.ok(markup.includes(copy), `${locale} must render its own hint copy`);
    for (const other of ['en', 'zh', 'ja'].filter((l) => l !== locale)) {
      assert.notEqual(copy, dict[other].thinkingDepthDesktopOnly, `${locale} hint must differ from ${other} (not pasted English)`);
    }
  }
});

test('the shipped effort-save path refuses to run where saving models is unsupported', async () => {
  // Extract setReasoningEffortForCurrent verbatim (same doctrine as
  // settings_race's catch extraction) and execute it against a recording
  // bridge: on the web combination the save must never be attempted — the
  // disabled pills are the visible half, this guard is the behavioral half.
  const source = fs.readFileSync(composerSharedPath, 'utf8').replace(/\r\n/g, '\n');
  const start = source.indexOf('function setReasoningEffortForCurrent(tier) {');
  assert.ok(start > 0, 'setReasoningEffortForCurrent must stay extractable');
  const end = source.indexOf('// An empty list used to return null outright', start);
  assert.ok(end > start, 'setReasoningEffortForCurrent must close before the empty-list comment');
  const fnSrc = source.slice(start, end);

  const runSave = async ({ capabilities }) => {
    const calls = { open: [], error: [], saveModel: [] };
    const bridge = { available: true, models: { saveModel: (model, options) => { calls.saveModel.push([model, options]); return Promise.resolve(); } } };
    const t = {
      uiSettingsDetail: { modelSaveRefusals: {} },
      saveModelFailed: 'generic-failed',
    };
    const fn = new Function(
      'bridge', 't', 'current', 'reasoningEffortValue', 'canPersistModelEdits',
      'setOpen', 'setEffortSaveError', 'parseSaveRefusal', 'refusalCopyFor',
      `return (async () => {\n${fnSrc}\nreturn setReasoningEffortForCurrent('low');\n})();`,
    );
    await fn(
      bridge, t, { ...MODEL, reasoning_effort: 'high' }, 'high', capabilities.includes('modelManagement'),
      (v) => calls.open.push(v),
      (v) => calls.error.push(v),
      null,
      null,
    );
    return calls;
  };

  const webCalls = await runSave({ capabilities: WEB_CAPABILITIES_SHIPPED });
  assert.deepEqual(
    webCalls.saveModel,
    [],
    'the effort-save path must not attempt save_model where modelManagement is false — the retry fallback could never succeed there',
  );
  assert.deepEqual(webCalls.open, [], 'no state churn may happen on the unsupported path');
  assert.deepEqual(webCalls.error, [], 'the unsupported path must be prevented, not reported as an error');

  const desktopCalls = await runSave({ capabilities: DESKTOP_CAPABILITIES });
  assert.equal(desktopCalls.saveModel.length, 1, 'desktop keeps saving the tier as before');
  assert.deepEqual(desktopCalls.open, [false], 'the success path still closes the popover');
  assert.ok(
    desktopCalls.error.every((value) => value === ''),
    'no failure copy may be reported on the desktop success path (the path only clears its state)',
  );
});
