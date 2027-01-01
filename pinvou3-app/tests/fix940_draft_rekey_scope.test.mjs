// Round-16 review P2 (F5): changing a web artifact from a relative to an
// absolute path must migrate the matching owner's draft key. The unsaved
// Markdown draft of a relative web path is keyed WITH the owning session
// (markdown-draft-cache scope); both reconciliation paths that replace the
// tracked path (reconcileArtifacts here, trackArtifact in the web lane) must
// pass the session scope to the rekey hook, or the scoped relative entry is
// invisible to the absolute lookup after the panel reopens — the draft is
// lost exactly in the rescue scenario the cache exists for.
//
// Sandbox loading mirrors queued_envelope_block_prefix.test.mjs: load the
// shared base into a vm context, attach the real draft cache as the rekey
// hook target, and drive the shared reconcileArtifacts body.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

import * as draftCacheMod from '../src/features/artifacts/markdown-draft-cache.mjs';

function loadSharedHelpers() {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(
    readFileSync(new URL('../src/shared/bridge-shared-helpers.js', import.meta.url), 'utf8').replace(/\r\n/g, '\n'),
    ctx,
  );
  const rekeyCalls = [];
  ctx.window.__PINVOU_MARKDOWN_DRAFT_REKEY__ = (from, to, scope) => {
    rekeyCalls.push([from, to, scope]);
    draftCacheMod.migrateMarkdownDraftKey(from, to, scope);
  };
  const state = {
    activeSessionId: 'sess-a',
    artifacts: [{ path: 'notes.md', basename: 'notes.md' }],
  };
  const shared = ctx.window.PinvouBridgeShared.create('tauriArtifactTracker', {
    state,
    notify: () => {},
    invoke: async (command) => {
      // Round-31 review P1: the absolute push must be the SAME resolved
      // workspace file (production geometry: the watcher reports paths under
      // sessions/<sid>/workspace), otherwise the same-file guard refuses to
      // move a draft key onto an unrelated file.
      if (command === 'list_workspace_files') return ['/home/u/.pinvou3/sessions/sess-a/workspace/notes.md'];
      return;
    },
    isScheduledRunSession: () => false,
    DELIVERABLE_EXTS: new Set(['md']),
  });
  return { shared, state, rekeyCalls };
}

test('round-16 F5: reconcile rel→abs migration carries the session scope and keeps the draft restorable', async () => {
  const { shared, rekeyCalls } = loadSharedHelpers();
  const owner = { id: 7 };
  // The editor registered the unsaved draft under the SCOPED relative key
  // (web form: scope prefix + relative path).
  draftCacheMod.rememberMarkdownDraft('notes.md', 'unsaved draft', 'B0', owner, 'sess-a');
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft('notes.md', 'B0', 'sess-a'),
    'unsaved draft',
    'precondition: the draft is restorable under the scoped relative key',
  );

  await shared.reconcileArtifacts('sess-a');

  assert.ok(
    rekeyCalls.some(([from, to, scope]) => from === 'notes.md' && to === '/home/u/.pinvou3/sessions/sess-a/workspace/notes.md' && scope === 'sess-a'),
    'the reconciliation path must pass the owning session scope to the rekey hook',
  );
  assert.ok(
    rekeyCalls.some(([from, to, scope]) => from === 'notes.md' && to === '/home/u/.pinvou3/sessions/sess-a/workspace/notes.md' && scope === undefined),
    'the unscoped legacy form migrates too (desktop form)',
  );
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft('/home/u/.pinvou3/sessions/sess-a/workspace/notes.md', 'B0'),
    'unsaved draft',
    'the draft must be restorable under the absolute key after the path change',
  );
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft('notes.md', 'B0', 'sess-a'),
    undefined,
    'the scoped relative key must not keep a stale duplicate',
  );
  // Disk contents unchanged: the record reconciles cleanly and survives.
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft('/home/u/.pinvou3/sessions/sess-a/workspace/notes.md', 'B0'),
    'unsaved draft',
    'a close, path change and reopen with unchanged disk contents keeps the draft',
  );
  draftCacheMod.discardMarkdownDraft('/home/u/.pinvou3/sessions/sess-a/workspace/notes.md');
});
