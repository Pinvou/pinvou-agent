#!/usr/bin/env node
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const source = readFileSync(
  path.join(here, '..', 'src', 'features', 'settings', 'SettingsView.jsx'),
  'utf8',
);

test('the memory save-refusal surface maps refusals to localized copy', () => {
  const squeezedSource = source.replace(/\s+/g, ' ');
  assert.match(
    squeezedSource,
    /const refusal = detail\.startsWith\('memory_profile_label_rejected'\);/,
    'the save lane must detect the backend memory_profile_label_rejected refusal',
  );
  assert.match(
    squeezedSource,
    /const message = refusal \? settingsCopy\.memoryProfileLabelRejected : settingsCopy\.memorySaveFailed;/,
    'both memory save errors must use tri-lingual copy (no raw English backend detail)',
  );
  assert.match(squeezedSource, /setMemoryEditorError\(message\);/, 'editor banner must render the localized message');
  assert.match(squeezedSource, /setProfileSaveError\(message\);/, 'profile banner must render the localized message');
  for (const locale of ['en', 'ja', 'zh']) {
    const dict = readFileSync(path.join(here, '..', 'src', 'shared', 'i18n', `${locale}.js`), 'utf8');
    assert.match(dict, /uiSettingsDetail\.memoryProfileLabelRejected\s*=/, `${locale} missing memoryProfileLabelRejected`);
  }
});
