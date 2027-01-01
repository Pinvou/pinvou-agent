#!/usr/bin/env node
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const source = readFileSync(path.join(here, '..', 'src', 'app', 'main.jsx'), 'utf8');

// Round-34 P2-7 (PR #1025 review): committed retention evictions now reach
// the frontend as `session:deleted` on every path (the command layer's own
// emissions for the mutated session, plus the composition-root deletion hook
// that covers the busy save-path sweep). The Code lane's selection cleanup
// is the consumer that makes this publishing meaningful, and it must clear
// ONLY a still-matching selection: a duplicate or late event must never
// clobber a newer selection the user made while the event was in flight.
assert.match(
  source,
  /tauriEvents\.listen\('session:deleted'/,
  'the app must listen for session:deleted (the event every committed deletion publishes)',
);
assert.match(
  source,
  /const deletedId = message && message\.payload && message\.payload\.id;/,
  'the handler must read the deleted id from the exact delete payload',
);
assert.match(
  source,
  /typeof deletedId === 'string' && deletedId === codexActiveIdRef\.current/,
  'the Code selection must be cleared ONLY when the deleted id still matches the current selection (latest-ref guard)',
);
assert.match(
  source,
  /if \(typeof deletedId === 'string' && deletedId === codexActiveIdRef\.current\) \{\s*updateActiveCodexSession\(null\);/,
  'the still-matching guard must hold the selection reset itself',
);
