#!/usr/bin/env node
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

import {
  MEMORY_REFUSAL_COPY,
  classifyMemoryLabelRefusal,
  memoryLabelRefusalKey,
  memoryLabelRefusalMessage,
  unwrapErrorMessage,
} from '../src/shared/memory-refusal.mjs';
import { dict } from './helpers/i18n-all.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const read = (...parts) => fs.readFileSync(path.join(root, ...parts), 'utf8');

const memoryRefusalSource = read('src', 'shared', 'memory-refusal.js');
const sharedHelpersSource = read('src', 'shared', 'bridge-shared-helpers.js');
const tauriMemorySource = read('src', 'platform', 'tauri', 'bridge', 'memory.js');
const tauriBridgeSource = read('src', 'platform', 'tauri', 'bridge.js');
const webBridgeSource = read('src', 'platform', 'web', 'bridge.js');

const REFUSAL_KEYS = [
  'memoryProfileLabelRejectedSubmitted',
  'memoryProfileLabelRejectedStored',
  'memoryProfileLabelRejectedCandidate',
  'memoryProfileLabelRejectedStoredRetained',
];

test('classifier unwraps Error wrappers and maps structured refusal sub-codes', () => {
  assert.equal(
    unwrapErrorMessage('Error: memory_profile_label_rejected:candidate: x'),
    'memory_profile_label_rejected:candidate: x',
  );
  assert.equal(
    unwrapErrorMessage(new Error('memory_profile_label_rejected:stored: x')),
    'memory_profile_label_rejected:stored: x',
  );
  assert.equal(unwrapErrorMessage('plain'), 'plain');
  assert.equal(unwrapErrorMessage(new Error('plain')), 'plain');

  const cases = [
    ['submitted', 'memory_profile_label_rejected:submitted: too long', 'memoryProfileLabelRejectedSubmitted'],
    ['stored', new Error('memory_profile_label_rejected:stored: stored label invalid'), 'memoryProfileLabelRejectedStored'],
    ['candidate', 'Error: memory_profile_label_rejected:candidate: candidate invalid', 'memoryProfileLabelRejectedCandidate'],
    ['stored_retained', new Error('memory_profile_label_rejected:stored_retained: stored other invalid'), 'memoryProfileLabelRejectedStoredRetained'],
  ];
  for (const [subcode, error, key] of cases) {
    assert.equal(classifyMemoryLabelRefusal(error), subcode);
    assert.equal(memoryLabelRefusalKey(error), key);
  }
  // Unstructured legacy prefix remains a refusal, mapped to the generic submitted copy.
  assert.equal(classifyMemoryLabelRefusal('memory_profile_label_rejected: legacy shape'), 'submitted');
  assert.equal(memoryLabelRefusalKey('memory_profile_label_rejected: legacy shape'), 'memoryProfileLabelRejectedSubmitted');
  // Non-refusal errors and ordinary failures stay unclassified.
  for (const error of ['network down', new Error('network down'), 'foo_memory_profile_label_rejected']) {
    assert.equal(classifyMemoryLabelRefusal(error), '');
    assert.equal(memoryLabelRefusalKey(error), '');
  }
});

test('shared copy is identical across the bridge copy table and all three i18n dictionaries', () => {
  const sortStrings = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
  for (const language of ['en', 'zh', 'ja']) {
    assert.deepEqual(Object.keys(MEMORY_REFUSAL_COPY[language]).sort(sortStrings), [...REFUSAL_KEYS].sort(sortStrings));
    for (const key of REFUSAL_KEYS) {
      const copy = MEMORY_REFUSAL_COPY[language][key];
      assert.equal(typeof copy, 'string');
      assert.ok(copy.length > 0);
      assert.equal(
        dict[language].uiSettingsDetail[key],
        copy,
        `${language}.uiSettingsDetail.${key} must come from the shared copy source`,
      );
    }
    assert.equal(
      dict[language].uiSettingsDetail.memorySaveFailed,
      language === 'zh'
        ? '保存记忆档案失败，请重试'
        : language === 'ja'
          ? 'メモリプロフィールの保存に失敗しました。再試行してください。'
          : 'Failed to save memory profile. Please try again.',
      `${language} generic save-failure copy must stay localized`,
    );
  }
  for (const key of REFUSAL_KEYS) {
    assert.match(MEMORY_REFUSAL_COPY.en[key], /\.$/, 'en sentences keep terminal punctuation');
  }
  assert.doesNotMatch(
    MEMORY_REFUSAL_COPY.ja.memoryProfileLabelRejectedSubmitted,
    /プロフィール名/,
    'ja must use the editor terminology 呼び名, not プロフィール名',
  );
  assert.match(MEMORY_REFUSAL_COPY.ja.memoryProfileLabelRejectedCandidate, /呼び名/);
  assert.match(MEMORY_REFUSAL_COPY.zh.memoryProfileLabelRejectedStored, /已保存的称呼/);
});

test('settings save messages localize every refusal cause and keep the trilingual fallback', () => {
  for (const language of ['en', 'zh', 'ja']) {
    const settingsCopy = dict[language].uiSettingsDetail;
    const localized = error => memoryLabelRefusalMessage(error, settingsCopy, settingsCopy.memorySaveFailed);
    assert.equal(
      localized(new Error('Error: memory_profile_label_rejected:submitted: too long')),
      MEMORY_REFUSAL_COPY[language].memoryProfileLabelRejectedSubmitted,
    );
    assert.equal(
      localized('memory_profile_label_rejected:stored: stored label invalid'),
      MEMORY_REFUSAL_COPY[language].memoryProfileLabelRejectedStored,
    );
    assert.equal(
      localized('memory_profile_label_rejected:candidate: candidate invalid'),
      MEMORY_REFUSAL_COPY[language].memoryProfileLabelRejectedCandidate,
    );
    assert.equal(
      localized(new Error('memory_profile_label_rejected:stored_retained: retained stored')),
      MEMORY_REFUSAL_COPY[language].memoryProfileLabelRejectedStoredRetained,
    );
    assert.equal(
      localized(new Error('disk full')),
      settingsCopy.memorySaveFailed,
      `${language} non-refusal failures must stay on localized generic copy`,
    );
  }
});

test('both bridge BT_TABLE language blocks carry the shared refusal copy', () => {
  const loadTable = (label, declaration) => {
    const windowObject = {};
    const context = vm.createContext({ window: windowObject, console });
    vm.runInContext(memoryRefusalSource, context, { filename: 'src/shared/memory-refusal.js' });
    vm.runInContext(`${declaration}\nwindow.__btTable = BT_TABLE;`, context, {
      filename: `${label}#BT_TABLE`,
    });
    return windowObject.__btTable;
  };

  const tauriStart = tauriBridgeSource.indexOf('  const BT_TABLE = {');
  const tauriEnd = tauriBridgeSource.indexOf('function isDefaultChatTitle', tauriStart);
  assert.ok(tauriStart >= 0 && tauriEnd > tauriStart, 'tauri BT_TABLE must exist');
  const tauriTable = loadTable('tauri', tauriBridgeSource.slice(tauriStart, tauriEnd));

  const webStart = webBridgeSource.indexOf('  const BT_TABLE = {');
  const webEnd = webBridgeSource.indexOf('\n  };', webStart);
  assert.ok(webStart >= 0 && webEnd > webStart, 'web BT_TABLE must exist');
  const webTable = loadTable('web', webBridgeSource.slice(webStart, webEnd + 5));

  for (const [label, table] of Object.entries({ tauri: tauriTable, web: webTable })) {
    for (const language of ['en', 'ja', 'zh']) {
      for (const key of REFUSAL_KEYS) {
        assert.equal(
          table[language][key],
          MEMORY_REFUSAL_COPY[language][key],
          `${label} BT_TABLE.${language}.${key} must resolve from the shared copy source`,
        );
      }
    }
  }
});

function loadTauriMemoryFeature({ language, invoke, bt }) {
  const windowObject = { __PINVOU_TAURI_BRIDGE_FEATURES__: {} };
  const context = vm.createContext({ window: windowObject, setTimeout, clearTimeout, console });
  vm.runInContext(memoryRefusalSource, context, { filename: 'src/shared/memory-refusal.js' });
  vm.runInContext(`${sharedHelpersSource}\n${tauriMemorySource}`, context, {
    filename: 'src/platform/tauri/bridge/memory.js',
  });
  const state = {
    activeSessionId: 'session-1',
    settings: { language },
    memory: { pending: [] },
    chatItems: [],
  };
  const systemItems = [];
  const api = windowObject.__PINVOU_TAURI_BRIDGE_FEATURES__.memory({
    state,
    notify() {},
    invoke,
    bt: bt || (key => windowObject.PinvouMemoryRefusal.copy[language][key] || key),
    addSystemItem(text) { systemItems.push(text); },
    runSyncOnSession(_sid, action) { action(); },
    patchItemById() {},
    patchItemByIdFor() {},
    addChatItem() {},
    timeStr() { return ''; },
  });
  return { api, systemItems };
}

test('candidate-card bridge resolves refusal sub-codes to localized copy and unwraps non-refusal errors', async () => {
  const rejection = error => async () => { throw error; };
  const cases = [
    ['memoryProfileLabelRejectedCandidate', 'memory_profile_label_rejected:candidate: candidate invalid'],
    ['memoryProfileLabelRejectedStoredRetained', 'Error: memory_profile_label_rejected:stored_retained: retained stored'],
    ['memoryProfileLabelRejectedStoredRetained', new Error('memory_profile_label_rejected:stored_retained: retained stored')],
  ];
  for (const language of ['en', 'zh', 'ja']) {
    for (const [key, error] of cases) {
      const rt = loadTauriMemoryFeature({ language, invoke: rejection(error) });
      await rt.api.confirmMemoryCandidate('memory-1', 'chat-item-1');
      assert.equal(rt.systemItems.length, 1);
      assert.equal(rt.systemItems[0], MEMORY_REFUSAL_COPY[language][key]);
    }
  }

  for (const error of [new Error('disk full'), 'Error: disk full']) {
    const rt = loadTauriMemoryFeature({
      language: 'en',
      invoke: rejection(error),
      bt: key => `${key}|`,
    });
    await rt.api.confirmMemoryCandidate('memory-1', 'chat-item-1');
    assert.equal(rt.systemItems.length, 1);
    assert.equal(rt.systemItems[0], 'memoryWriteFailed|disk full');
    assert.doesNotMatch(rt.systemItems[0], /^memoryWriteFailed\|Error: /);
  }
});

test('SettingsView save lane delegates to the shared localized refusal helper', () => {
  const source = read('src', 'features', 'settings', 'SettingsView.jsx').replace(/\s+/g, ' ');
  assert.match(
    source,
    /const message = memoryLabelRefusalMessage\(error, settingsCopy, settingsCopy\.memorySaveFailed\);/,
    'the save lane must use the shared helper to pick localized refusal copy or generic fallback',
  );
  assert.match(source, /setMemoryEditorError\(message\);/, 'editor banner must render the localized message');
  assert.match(source, /setProfileSaveError\(message\);/, 'profile banner must render the localized message');
  assert.doesNotMatch(
    source,
    /detail\.startsWith\(['"]memory_profile_label_rejected/,
    'SettingsView must not duplicate the backend prefix classification',
  );
});
