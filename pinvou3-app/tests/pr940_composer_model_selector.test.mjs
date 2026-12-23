import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

import { selectableModels } from '../src/shared/model-options.js';
import { LOCAL_CONFIG_SOURCE, sameModelSelectionRef } from '../src/features/settings/model-catalog-selection.js';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const source = fs.readFileSync(path.join(appRoot, 'src', 'features', 'settings', 'composer-shared.jsx'), 'utf8')
  .replace(/\r\n/g, '\n');
const transpiled = ts.transpileModule(source, {
  compilerOptions: {
    jsx: ts.JsxEmit.ReactJSX,
    module: ts.ModuleKind.CommonJS,
    target: ts.ScriptTarget.ES2021,
    esModuleInterop: true,
  },
  fileName: 'composer-shared.jsx',
}).outputText;

const ComposerPopoverStub = function ComposerPopoverStub() {};
const ReasoningTierPickerStub = function ReasoningTierPickerStub() {};
const ToggleStub = function ToggleStub() {};
const StatusChipStub = function StatusChipStub() {};

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

const flushMicrotasks = () => new Promise(resolve => { setImmediate(resolve); });

// Minimal deterministic React hook runtime (useState/useRef/useEffect + jsx object tree).
// Event handlers re-render synchronously so assertions read committed state directly.
function createHookRuntime() {
  const hooks = [];
  let cursor = 0;
  let rendering = false;
  let dirty = false;
  let pendingEffects = [];
  let lastProps = null;
  let tree = null;

  function render(renderFn, props) {
    lastProps = props;
    do {
      dirty = false;
      cursor = 0;
      pendingEffects = [];
      rendering = true;
      activeRuntime = runtime;
      try {
        tree = renderFn(props);
      } finally {
        activeRuntime = null;
        rendering = false;
      }
      const batch = pendingEffects;
      pendingEffects = [];
      for (const item of batch) {
        if (item.cleanup) item.cleanup();
        const cleanup = item.cb();
        item.slot.cleanup = typeof cleanup === 'function' ? cleanup : null;
      }
    } while (dirty);
    return tree;
  }

  const runtime = {
    useState(initial) {
      const slotIndex = cursor++;
      if (!hooks[slotIndex]) {
        hooks[slotIndex] = { value: typeof initial === 'function' ? initial() : initial };
      }
      const slot = hooks[slotIndex];
      const setValue = (next) => {
        const value = typeof next === 'function' ? next(slot.value) : next;
        if (Object.is(value, slot.value)) return;
        slot.value = value;
        if (rendering) dirty = true;
        else if (lastProps !== null) render(activeRenderFn, lastProps);
      };
      return [slot.value, setValue];
    },
    useRef(initial) {
      const slotIndex = cursor++;
      if (!hooks[slotIndex]) hooks[slotIndex] = { current: initial };
      return hooks[slotIndex];
    },
    useEffect(cb, deps) {
      const slotIndex = cursor++;
      const prev = hooks[slotIndex];
      const changed = !prev || !deps || !prev.deps || deps.length !== prev.deps.length
        || deps.some((d, k) => !Object.is(d, prev.deps[k]));
      const slot = { kind: 'effect', deps, cleanup: prev ? prev.cleanup : null };
      hooks[slotIndex] = slot;
      if (changed) pendingEffects.push({ slot, cb });
    },
  };
  let activeRuntime = null;
  let activeRenderFn = null;

  return {
    react: {
      useState: (...args) => activeRuntime.useState(...args),
      useRef: (...args) => activeRuntime.useRef(...args),
      useEffect: (...args) => activeRuntime.useEffect(...args),
      useCallback: fn => fn,
      useMemo: fn => fn(),
      useReducer: () => { throw new Error('unexpected useReducer'); },
    },
    mount(renderFn, props) {
      activeRenderFn = renderFn;
      return render(renderFn, props);
    },
    rerender(props) {
      return render(activeRenderFn, props);
    },
    getTree() {
      return tree;
    },
  };
}

function loadComposerModule(harnessState) {
  const iconCache = new Map();
  const iconModule = new Proxy({}, {
    get(_target, prop) {
      if (!iconCache.has(prop)) iconCache.set(prop, function IconStub() {});
      return iconCache.get(prop);
    },
  });
  const tModule = { jsx: (type, props) => ({ type, props: props || {} }), jsxs: (type, props) => ({ type, props: props || {} }), Fragment: 'FRAGMENT' };
  const bridgeStub = harnessState.bridge;
  const modules = {
    react: harnessState.react,
    'react/jsx-runtime': tModule,
    'react/jsx-dev-runtime': tModule,
    'react-dom': { createPortal: children => children },
    '../../components/icons.jsx': iconModule,
    '../../components/ComposerPopover.jsx': { ComposerPopover: ComposerPopoverStub },
    '../../components/Toggle.jsx': { Toggle: ToggleStub },
    '../../hooks/useBridge.js': { bridge: bridgeStub, useBridgeState: () => ({}) },
    '../../shared/model-options.js': { selectableModels },
    './model-catalog-selection.js': { LOCAL_CONFIG_SOURCE, sameModelSelectionRef },
    '../../shared/platform.js': { can: capability => harnessState.canImpl(capability) },
    './composer-tool-menu-logic.js': {
      buildComposerToolMenuState: () => ({}),
      createToggleWriteGate: () => ({}),
      TOGGLE_WRITE_KEY_PROJECT_SKILLS: 'project',
    },
    '../../platform/tauri/client.js': { invokeTauri: async () => null },
    '../artifacts/artifact-preview-navigation.js': {
      ARTIFACT_PREVIEW_REQUEST_SIZE: 1,
      artifactPreviewContentSizeFromMessage: () => null,
      artifactPreviewExternalUrlFromMessage: () => null,
      artifactPreviewFrameWheelFromMessage: () => null,
      buildArtifactPreviewDocument: () => '',
    },
    './model-catalog.js': {
      groupModelsForSelector: models => ({ preset: models, custom: [] }),
      selectorMainLabel: m => m.label || m.id,
      selectorSubLabel: () => '',
      normalizeStoredReasoningEffort: () => null,
    },
    './local-server-tiers.jsx': {
      ReasoningTierPicker: ReasoningTierPickerStub,
      useModelReasoningTierState: () => ({
        isLocalCompatible: false,
        probePending: false,
        reasoningEffortTiers: [],
        noControlThinking: false,
        reasoningEffortDisplay: null,
      }),
    },
    './StatusChip.jsx': { StatusChip: StatusChipStub },
  };
  const module = { exports: {} };
  const requireStub = (specifier) => {
    if (specifier in modules) return modules[specifier];
    return new Proxy({}, { get: () => function () {} });
  };
  const windowStub = { addEventListener() {} };
  const context = vm.createContext({ console, window: windowStub, module, exports: module.exports, require: requireStub, Map, Set, Object, Array, Promise });
  vm.runInContext(`(function(exports, require, module) { ${transpiled}\n})(module.exports, require, module);`, context, { filename: 'composer-shared.cjs' });
  return module.exports;
}

function walk(node, visit) {
  if (node === null || node === undefined || typeof node !== 'object') return;
  if (Array.isArray(node)) {
    for (const child of node) walk(child, visit);
    return;
  }
  visit(node);
  if (node.props && node.props.children !== undefined) walk(node.props.children, visit);
}

function textOf(node) {
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(textOf).join('');
  return node.props && node.props.children !== undefined ? textOf(node.props.children) : '';
}

const baseT = {
  modelNonePick: 'Select model',
  modelSwitchBusy: 'busy',
  composerModelLabel: value => value,
  modelGroupPreset: 'Preset',
  modelGroupCustom: 'Custom',
  thinkingDepth: 'Thinking',
  saveModelFailed: 'save failed',
  uiSettingsDetail: { modelSwitchFailed: 'switch failed' },
};

function mountSelector(initialOverrides = {}) {
  const canState = { sessionModelSwitch: true };
  const switchCalls = [];
  const harnessState = {
    bridge: {
      available: true,
      models: {
        switchModel: async () => { throw new Error('unexpected bridge switchModel'); },
        saveModel: async () => null,
      },
      interaction: {},
    },
    canImpl: capability => (capability in canState ? canState[capability] : false),
    react: null,
  };
  const hookRuntime = createHookRuntime();
  harnessState.react = hookRuntime.react;
  const exportsObj = loadComposerModule(harnessState);
  const bs = Object.assign({
    activeSessionId: 's-A',
    busy: false,
    savedModels: [
      { id: 'm-a', label: 'Model A' },
      { id: 'm-b', label: 'Model B' },
      { id: 'm-c', label: 'Model C' },
    ],
    activeModelId: null,
    currentSessionModelId: null,
    currentSessionModelRef: null,
    defaultModelRef: null,
    modeState: { multiAgent: false },
  }, initialOverrides.bs || {});

  const props = Object.assign({ t: baseT, bs, compact: false }, initialOverrides.props || {});
  if (initialOverrides.withOnSwitchModel !== false) {
    props.onSwitchModel = async (sid, modelId) => {
      const d = deferred();
      switchCalls.push({ sid, modelId, deferred: d });
      return d.promise;
    };
  }

  hookRuntime.mount(exportsObj.ComposerModelSelector, props);

  const api = {
    switchCalls,
    canState,
    get tree() { return hookRuntime.getTree(); },
    rerender(overrides = {}) {
      if (overrides.bs) Object.assign(bs, overrides.bs);
      if (overrides.props) Object.assign(props, overrides.props);
      hookRuntime.rerender(props);
      return hookRuntime.getTree();
    },
    trigger() {
      const buttons = [];
      walk(hookRuntime.getTree(), n => { if (n.type === 'button') buttons.push(n); });
      return buttons[0];
    },
    popover() {
      let found = null;
      walk(hookRuntime.getTree(), n => { if (n.type === ComposerPopoverStub && !found) found = n; });
      return found;
    },
    rowButton(label) {
      let found = null;
      walk(api.popover().props.children, n => {
        if (n.type === 'button' && n.props && typeof n.props.onClick === 'function' && textOf(n).includes(label)) found = n;
      });
      assert.ok(found, `model row button not found for ${label}`);
      return found;
    },
    alertNodes() {
      const alerts = [];
      walk(hookRuntime.getTree(), n => { if (n.props && n.props.role === 'alert') alerts.push(n); });
      return alerts;
    },
  };
  return api;
}

const plain = value => JSON.parse(JSON.stringify(value));

test('resolveComposerEffectiveModelRef and canPickComposerModel unit contracts', () => {
  const exportsObj = loadComposerModule({
    bridge: { available: true },
    canImpl: () => false,
    react: createHookRuntime().react,
  });
  const { resolveComposerEffectiveModelRef, canPickComposerModel } = exportsObj;
  assert.equal(typeof resolveComposerEffectiveModelRef, 'function');
  assert.equal(typeof canPickComposerModel, 'function');

  const chatBase = {
    sessionModelRefProp: undefined,
    sessionModelIdProp: undefined,
    currentSessionModelRef: null,
    defaultModelRef: null,
    currentSessionModelId: null,
    activeModelId: null,
    fallbackModelId: 'm-first',
  };
  assert.deepEqual(plain(resolveComposerEffectiveModelRef(chatBase)), { source: LOCAL_CONFIG_SOURCE, saved_model_id: 'm-first' });
  assert.equal(resolveComposerEffectiveModelRef({ ...chatBase, activeModelId: 'm-active' }).saved_model_id, 'm-active');
  assert.equal(resolveComposerEffectiveModelRef({ ...chatBase, activeModelId: 'm-gone', activeModelIdKnown: false }).saved_model_id, 'm-first');
  assert.equal(resolveComposerEffectiveModelRef({ ...chatBase, currentSessionModelId: 'm-sess', activeModelId: 'm-active' }).saved_model_id, 'm-sess');

  const sessionRef = { source: LOCAL_CONFIG_SOURCE, saved_model_id: 'm-session-ref' };
  const defaultRef = { source: LOCAL_CONFIG_SOURCE, saved_model_id: 'm-default-ref' };
  assert.equal(resolveComposerEffectiveModelRef({ ...chatBase, currentSessionModelRef: sessionRef, defaultModelRef: defaultRef }),
    sessionRef, 'currentSessionModelRef keeps priority over defaultModelRef');
  assert.equal(resolveComposerEffectiveModelRef({ ...chatBase, defaultModelRef: defaultRef, activeModelId: 'm-active' }),
    defaultRef, 'defaultModelRef keeps priority over legacy activeModelId ref in chat lane');

  const hostRef = { source: LOCAL_CONFIG_SOURCE, saved_model_id: 'm-host-ref' };
  assert.equal(resolveComposerEffectiveModelRef({
    ...chatBase,
    sessionModelRefProp: hostRef,
    currentSessionModelRef: sessionRef,
    defaultModelRef: defaultRef,
  }), hostRef, 'explicit host sessionModelRefProp never borrows chat refs');

  assert.deepEqual(plain(resolveComposerEffectiveModelRef({ ...chatBase, fallbackModelId: null })), {
    source: LOCAL_CONFIG_SOURCE, saved_model_id: null,
  });

  assert.equal(canPickComposerModel({ busy: false, canSwitchModels: true, switchPending: false }), true);
  assert.equal(canPickComposerModel({ busy: true, canSwitchModels: true, switchPending: false }), false);
  assert.equal(canPickComposerModel({ busy: false, canSwitchModels: false, switchPending: false }), false);
  assert.equal(canPickComposerModel({ busy: false, canSwitchModels: true, switchPending: true }), false);
});

test('chip label falls back to first selectable saved model when session/default/active are all null', () => {
  const h = mountSelector({
    bs: {
      savedModels: [{ label: 'idless broken row' }, { id: 'm-a', label: 'Model A' }, { id: 'm-b', label: 'Model B' }],
      activeModelId: null,
      currentSessionModelId: null,
      defaultModelRef: null,
      currentSessionModelRef: null,
    },
  });
  assert.match(textOf(h.trigger()), /Model A/u, 'chip shows first selectable model instead of modelNonePick');
  assert.ok(!textOf(h.trigger()).includes('Select model'));

  h.rerender({ bs: { activeModelId: 'm-b' } });
  assert.match(textOf(h.trigger()), /Model B/u, 'activeModelId still preferred over fallback');

  h.rerender({ bs: { activeModelId: null, savedModels: [] } });
  assert.match(textOf(h.trigger()), /Select model/u, 'no saved models at all still shows modelNonePick');
});

test('pick() popover race guards, dismissal tracking and error resets on the real component', async () => {
  const h = mountSelector();
  // Open popover initially.
  h.trigger().props.onClick();
  assert.equal(h.popover().props.open, true, 'trigger click opens popover');

  // 1. Start switch to Model B: guards pass, popover closes for the switch.
  h.rowButton('Model B').props.onClick();
  await flushMicrotasks();
  assert.equal(h.switchCalls.length, 1);
  assert.equal(h.switchCalls[0].modelId, 'm-b');
  assert.equal(h.popover().props.open, false);

  // User re-opens popover while switch IPC is in flight and clicks Model C.
  h.trigger().props.onClick();
  assert.equal(h.popover().props.open, true, 'user reopened popover mid-switch');
  h.rowButton('Model C').props.onClick();
  await flushMicrotasks();
  assert.equal(h.switchCalls.length, 1, 'pending-guard click must not fire a second switch IPC');
  assert.equal(h.popover().props.open, true, 'pending-guard click must NOT close the open popover');

  // First switch resolves cleanly → popover closes, error clear.
  h.switchCalls[0].deferred.resolve();
  await flushMicrotasks();
  assert.equal(h.popover().props.open, false, 'settled switch closes popover');

  // 2. Late failure after explicit user dismissal must NOT reopen popover or surface error.
  h.trigger().props.onClick(); // open
  h.rowButton('Model B').props.onClick(); // starts second switch; pick closes popover
  await flushMicrotasks();
  assert.equal(h.switchCalls.length, 2);
  // User re-opens and explicitly dismisses via popover onClose before failure settles.
  h.trigger().props.onClick();
  assert.equal(h.popover().props.open, true);
  h.popover().props.onClose();
  assert.equal(h.popover().props.open, false);
  h.switchCalls[1].deferred.reject(new Error('switch failed'));
  await flushMicrotasks();
  assert.equal(h.popover().props.open, false, 'late failure after user dismissal must not force popover open');
  assert.equal(h.alertNodes().length, 0, 'dismissed late failure does not leave stale alert state');

  // 3. Control case: user did NOT dismiss after pick's auto-close → failure reopens popover WITH alert.
  h.trigger().props.onClick();
  h.rowButton('Model B').props.onClick();
  await flushMicrotasks();
  assert.equal(h.switchCalls.length, 3);
  h.switchCalls[2].deferred.reject(new Error('switch failed'));
  await flushMicrotasks();
  assert.equal(h.popover().props.open, true, 'undismissed switch failure reopens popover so error is reachable');
  assert.equal(h.alertNodes().length, 1, 'modelSwitchError alert rendered');

  // 4. Error resets on popover close and reopen.
  h.popover().props.onClose();
  assert.equal(h.popover().props.open, false);
  h.trigger().props.onClick();
  assert.equal(h.popover().props.open, true);
  assert.equal(h.alertNodes().length, 0, 'modelSwitchError reset on popover close');

  // 5. Already-displayed modelSwitchError resets when activeSessionId changes.
  h.rowButton('Model B').props.onClick();
  await flushMicrotasks();
  const sessionSwitchCall = h.switchCalls[h.switchCalls.length - 1];
  sessionSwitchCall.deferred.reject(new Error('switch failed'));
  await flushMicrotasks();
  assert.equal(h.alertNodes().length, 1, 'precondition: error alert visible before session switch');
  h.rerender({ bs: { activeSessionId: 's-B' } });
  assert.equal(h.alertNodes().length, 0, 'session A modelSwitchError must not render under session B');

  // 6. Late failure from old session after switching cannot reopen popover or set error under new session.
  h.trigger().props.onClick(); // open under B
  h.rowButton('Model B').props.onClick();
  await flushMicrotasks();
  const oldSessionCall = h.switchCalls[h.switchCalls.length - 1];
  h.rerender({ bs: { activeSessionId: 's-C' } });
  oldSessionCall.deferred.reject(new Error('late B failure'));
  await flushMicrotasks();
  assert.equal(h.popover().props.open, false, 'session switch invalidates in-flight failure reopen');
  assert.equal(h.alertNodes().length, 0, 'no old-session error under new session');
});
