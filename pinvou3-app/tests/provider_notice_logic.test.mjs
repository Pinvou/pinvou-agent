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
  // Round-44 review: notices and their timers are keyed per agent — one
  // agent's notify must never clear another agent's active toast or timer.
  assert.match(
    source,
    /timers\.set\(\s*agent,\s*window\.setTimeout\(\s*\(\) => \{[\s\S]{0,300}providerNoticeDurationMs\(kind\),?\s*\),?\s*\);/,
    'each agent\'s notice timer must be armed through providerNoticeDurationMs',
  );
  // Round-38 review: the parked per-agent deletion warnings deliver through
  // the same notify pipeline, and every rendered notice is bound to the
  // agent it belongs to — the old single-warning call no longer matches the
  // source, and an unscoped notice used to linger on another tab for the
  // whole toast duration.
  assert.match(source, /notify\(parked\.join\('\\n'\), 'warn', agent\)/);
  assert.match(
    source,
    /notices\.get\(activeAgent\)/,
    "a rendered notice must be the selected tab's own entry so one tab's feedback never shows on another tab",
  );
});
