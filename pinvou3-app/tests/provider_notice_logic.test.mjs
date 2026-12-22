import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  PROVIDER_NOTICE_DEFAULT_DURATION_MS,
  PROVIDER_NOTICE_WARN_DURATION_MS,
  providerNoticeDurationMs,
} from '../src/features/settings/provider-notice-logic.js';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('warn notices stay readable longer than the default ok toast', () => {
  assert.equal(providerNoticeDurationMs('ok'), PROVIDER_NOTICE_DEFAULT_DURATION_MS);
  assert.equal(providerNoticeDurationMs(), PROVIDER_NOTICE_DEFAULT_DURATION_MS);
  assert.equal(providerNoticeDurationMs('warn'), PROVIDER_NOTICE_WARN_DURATION_MS);
  assert.ok(PROVIDER_NOTICE_DEFAULT_DURATION_MS < 5000);
  assert.ok(PROVIDER_NOTICE_WARN_DURATION_MS >= 12000);
});

test('ProvidersSection drives its notice timer through providerNoticeDurationMs', () => {
  const source = fs.readFileSync(
    path.join(root, 'src/features/settings/ProvidersSection.jsx'),
    'utf8',
  );
  assert.match(source, /setTimeout\(\s*\(\)\s*=>\s*setNotice\(''\),\s*providerNoticeDurationMs\(kind\),?\s*\)/);
  assert.match(source, /notify\(warning,\s*'warn'\)/);
});
