// PR #940 round-31 review P1 (finding 2): a Web draft can be saved over a
// DIFFERENT file in the same session. The rel→abs rekey sites pair candidates
// by basename: an unsaved edit to sub/notes.md (failed save, draft cached
// under the scoped relative key) plus a root-level notes.md appearing with
// the same template moves the scoped record onto the absolute key of the
// root file; markdown-draft-cache then accepts it for the root file because
// the initial contents match, and reopening arms autosave with the other
// file's draft — the next save writes sub/notes.md's draft over notes.md.
// Fix: a key may only move when both forms resolve to the SAME workspace
// file. These regressions mirror the reviewer's scenario against every
// rel→abs rekey site (shared reconcileArtifacts, the web lane trackArtifact,
// the desktop artifact-tracker, mergeHydratedArtifacts) and pin that:
// - the wrong-file pair never moves a key (both files keep their own
//   contents: the root file's peek finds no draft, the sub file's draft
//   stays rescuable under its own scoped key);
// - the same-file pair still migrates (round-16 rescue semantics preserved).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import * as draftCacheMod from '../src/features/artifacts/markdown-draft-cache.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const readSource = (relative) =>
  readFileSync(path.join(appRoot, 'src', relative), 'utf8').replace(/\r\n/g, '\n');

const SESSION = 'sess-a';
// Production geometry: the watcher and list_workspace_files only report files
// under the session tree (platform/paths.rs: sessions/<sid>/workspace).
const WORKSPACE_ROOT = `/home/u/.pinvou3/sessions/${SESSION}/workspace`;

function freshCache() {
  // The draft cache is a module-level singleton; the suite's assertions
  // clean up every record they create, so a shared instance is safe.
  return draftCacheMod;
}

function attachRekeyHook(ctx, cache) {
  const calls = [];
  ctx.window.__PINVOU_MARKDOWN_DRAFT_REKEY__ = (from, to, scope) => {
    calls.push([from, to, scope]);
    cache.migrateMarkdownDraftKey(from, to, scope);
  };
  return calls;
}

function loadShared(state, workspaceFiles, scopeName = 'tauriArtifactTracker') {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(readSource('shared/bridge-shared-helpers.js'), ctx, {
    filename: 'shared/bridge-shared-helpers.js',
  });
  const cache = freshCache();
  const rekeyCalls = attachRekeyHook(ctx, cache);
  const invokeCalls = [];
  const shared = ctx.window.PinvouBridgeShared.create(scopeName, {
    state,
    notify: () => {},
    invoke: async (command, payload) => {
      invokeCalls.push([command, payload]);
      if (command === 'list_workspace_files') return workspaceFiles;
      return null;
    },
    isScheduledRunSession: () => false,
    DELIVERABLE_EXTS: new Set(['md']),
  });
  return { shared, state, rekeyCalls, cache, invokeCalls };
}

const SUB_DRAFT = 'unsaved sub/notes.md draft';
const BASELINE = 'B0-template';

function rememberSubDraft(cache) {
  const owner = { id: 7 };
  cache.rememberMarkdownDraft('sub/notes.md', SUB_DRAFT, BASELINE, owner, SESSION);
  return owner;
}

// ── Site 1 (reviewer-cited): shared reconcileArtifacts ──────────────────────

test('round-31 finding 2: reconcile must not move a sub/notes.md draft onto a different root notes.md', async () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub/notes.md', basename: 'notes.md' }],
  };
  // A different root-level notes.md appears with the same initial template.
  const rootNotes = `${WORKSPACE_ROOT}/notes.md`;
  const { shared, rekeyCalls } = loadShared(state, [rootNotes]);
  rememberSubDraft(cache);
  assert.equal(
    cache.peekRestorableMarkdownDraft('sub/notes.md', BASELINE, SESSION),
    SUB_DRAFT,
    'precondition: the failed-save draft is rescuable under its scoped key',
  );

  await shared.reconcileArtifacts(SESSION);

  assert.ok(
    !rekeyCalls.some(([from, to]) => from === 'sub/notes.md' && to === rootNotes),
    'a basename collision with a DIFFERENT file must not move the draft key',
  );
  // Both files keep their own contents: reopening the root file arms no
  // autosave (no draft adopted), and the sub file's draft stays rescuable.
  assert.equal(
    cache.peekRestorableMarkdownDraft(rootNotes, BASELINE),
    undefined,
    'the root notes.md must not adopt the other file’s draft (its disk content stays its own)',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft('sub/notes.md', BASELINE, SESSION),
    SUB_DRAFT,
    'the sub/notes.md draft must stay rescuable for its own file',
  );
  cache.discardMarkdownDraft('sub/notes.md', SESSION);
});

test('round-31 finding 2 control: reconcile still migrates when the absolute path IS the same file', async () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub/notes.md', basename: 'notes.md' }],
  };
  const sameFile = `${WORKSPACE_ROOT}/sub/notes.md`;
  const { shared, rekeyCalls } = loadShared(state, [sameFile]);
  rememberSubDraft(cache);

  await shared.reconcileArtifacts(SESSION);

  assert.ok(
    rekeyCalls.some(([from, to, scope]) => from === 'sub/notes.md' && to === sameFile && scope === SESSION),
    'the same resolved workspace file still migrates the scoped record',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft(sameFile, BASELINE),
    SUB_DRAFT,
    'the draft is restorable under the absolute key after a genuine path-form change',
  );
  cache.discardMarkdownDraft(sameFile);
});

// ── Site 2 (reviewer-cited): web lane trackArtifact ─────────────────────────

// The web lane carries trackArtifact inline (not via the shared factory);
// extract the exact function body the bridge runs so the regression exercises
// the production site, not a copy.
function extractWebTrackArtifact() {
  const source = readSource('platform/web/bridge.js');
  const marker = 'function trackArtifact(path) {';
  const start = source.indexOf(marker);
  assert.notEqual(start, -1, 'web bridge must define trackArtifact');
  const open = source.indexOf('{', start);
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    if (source[i] === '{') depth += 1;
    else if (source[i] === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(start, i + 1);
    }
  }
  assert.fail('unbalanced braces extracting trackArtifact');
}

function loadWebTrackArtifact(state, cache) {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(readSource('shared/bridge-shared-helpers.js'), ctx, {
    filename: 'shared/bridge-shared-helpers.js',
  });
  const shared = ctx.window.PinvouBridgeShared.create('web', { state, notify: () => {} });
  const rekeyCalls = attachRekeyHook(ctx, cache);
  const trackArtifact = new Function(
    'state',
    'basename',
    'isAbsPath',
    'notify',
    'artifactBelongsToSession',
    'sameResolvedWorkspaceFile',
    'window',
    `${extractWebTrackArtifact()}\nreturn trackArtifact;`,
  );
  const run = (p) =>
    trackArtifact(
      state,
      shared.basename,
      shared.isAbsPath,
      () => {},
      (pathValue, sid) => shared.artifactBelongsToSession(pathValue, sid),
      (from, to, sid) => shared.sameResolvedWorkspaceFile(from, to, sid),
      ctx.window,
    )(p);
  return { run, rekeyCalls, state };
}

test('round-31 finding 2: web trackArtifact must not move a draft across different files', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub/notes.md', basename: 'notes.md' }],
  };
  const rootNotes = `${WORKSPACE_ROOT}/notes.md`;
  const { run, rekeyCalls } = loadWebTrackArtifact(state, cache);
  rememberSubDraft(cache);

  run(rootNotes); // the disk watcher pushes the root file's absolute path

  assert.ok(
    !rekeyCalls.some(([from, to]) => from === 'sub/notes.md' && to === rootNotes),
    'the web tracker must not move the scoped record to a different file’s key',
  );
  assert.equal(cache.peekRestorableMarkdownDraft(rootNotes, BASELINE), undefined);
  assert.equal(
    cache.peekRestorableMarkdownDraft('sub/notes.md', BASELINE, SESSION),
    SUB_DRAFT,
  );
  cache.discardMarkdownDraft('sub/notes.md', SESSION);
});

test('round-31 finding 2 control: web trackArtifact still rekeys the same file', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub/notes.md', basename: 'notes.md' }],
  };
  const sameFile = `${WORKSPACE_ROOT}/sub/notes.md`;
  const { run, rekeyCalls } = loadWebTrackArtifact(state, cache);
  rememberSubDraft(cache);

  run(sameFile);

  assert.ok(
    rekeyCalls.some(([from, to]) => from === 'sub/notes.md' && to === sameFile),
    'the same file still migrates (relative→absolute form change)',
  );
  assert.equal(cache.peekRestorableMarkdownDraft(sameFile, BASELINE), SUB_DRAFT);
  cache.discardMarkdownDraft(sameFile);
});

// ── Round-36 finding 2: the dot-prefixed relative form ──────────────────────
// The tracker can hold "./sub/notes.md" (a tool arg spelled with a
// current-directory segment). It names the SAME workspace file as
// "sub/notes.md", but every comparison in sameResolvedWorkspaceFile was
// verbatim, so when the watcher reported the file's absolute path the rekey
// never fired: the tracker swapped the entry to the absolute form while the
// scoped draft stayed under the "./sub/notes.md" key — reopening by the
// absolute path (verbatim cache contract) found nothing and showed the disk
// version, stranding the failed-save draft.

test('round-36 finding 2: web trackArtifact rekeys the dot-prefixed form of the same file', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: './sub/notes.md', basename: 'notes.md' }],
  };
  const sameFile = `${WORKSPACE_ROOT}/sub/notes.md`;
  const { run, rekeyCalls } = loadWebTrackArtifact(state, cache);
  cache.rememberMarkdownDraft('./sub/notes.md', SUB_DRAFT, BASELINE, { id: 7 }, SESSION);

  run(sameFile); // the watcher reports the same file by its absolute path

  assert.ok(
    rekeyCalls.some(([from, to]) => from === './sub/notes.md' && to === sameFile),
    'the dot-prefixed relative form of the SAME file must move the draft key',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft(sameFile, BASELINE),
    SUB_DRAFT,
    'reopening by the absolute path must find the draft (same disk contents)',
  );
  cache.discardMarkdownDraft(sameFile);
});

test('round-36 finding 2: dot stripping must not move a draft across different directories', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: './sub/notes.md', basename: 'notes.md' }],
  };
  const otherDir = `${WORKSPACE_ROOT}/other/notes.md`;
  const { run, rekeyCalls } = loadWebTrackArtifact(state, cache);
  cache.rememberMarkdownDraft('./sub/notes.md', SUB_DRAFT, BASELINE, { id: 7 }, SESSION);

  run(otherDir); // a same-named file in a DIFFERENT directory

  assert.ok(
    !rekeyCalls.some(([from, to]) => from === './sub/notes.md' && to === otherDir),
    'the dot-prefixed form must not match a different directory’s file',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft(otherDir, BASELINE),
    undefined,
    'the other file must not adopt the draft',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft('./sub/notes.md', BASELINE, SESSION),
    SUB_DRAFT,
    'the draft stays rescuable under its own key',
  );
  cache.discardMarkdownDraft('./sub/notes.md', SESSION);
});

// ── Round-42 finding: the repeated-separator relative form ──────────────────
// The tracker can hold "sub//notes.md" (a tool arg spelled with a doubled
// interior separator). It names the SAME workspace file as "sub/notes.md",
// but the tail comparison against the watcher's absolute report kept the
// extra separator, so the rekey never fired: the tracker swapped the entry
// to the absolute path while the draft stayed under the doubled key —
// reopening by the absolute path (verbatim cache contract) found nothing and
// showed the disk version, stranding the failed-save draft.

test('round-42: web trackArtifact rekeys the repeated-separator form of the same file', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub//notes.md', basename: 'notes.md' }],
  };
  const sameFile = `${WORKSPACE_ROOT}/sub/notes.md`;
  const { run, rekeyCalls } = loadWebTrackArtifact(state, cache);
  cache.rememberMarkdownDraft('sub//notes.md', SUB_DRAFT, BASELINE, { id: 7 }, SESSION);

  run(sameFile); // the watcher reports the same file by its absolute path

  assert.ok(
    rekeyCalls.some(([from, to]) => from === 'sub//notes.md' && to === sameFile),
    'the repeated-separator relative form of the SAME file must move the draft key',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft(sameFile, BASELINE),
    SUB_DRAFT,
    'reopening by the absolute path must find the draft (same disk contents)',
  );
  cache.discardMarkdownDraft(sameFile);
});

test('round-42: separator collapsing must not move a draft across different directories', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub//notes.md', basename: 'notes.md' }],
  };
  const otherDir = `${WORKSPACE_ROOT}/other/notes.md`;
  const { run, rekeyCalls } = loadWebTrackArtifact(state, cache);
  cache.rememberMarkdownDraft('sub//notes.md', SUB_DRAFT, BASELINE, { id: 7 }, SESSION);

  run(otherDir); // a same-named file in a DIFFERENT directory

  assert.ok(
    !rekeyCalls.some(([from, to]) => from === 'sub//notes.md' && to === otherDir),
    'the doubled-separator form must not match a different directory’s file',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft(otherDir, BASELINE),
    undefined,
    'the other file must not adopt the draft',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft('sub//notes.md', BASELINE, SESSION),
    SUB_DRAFT,
    'the draft stays rescuable under its own key',
  );
  cache.discardMarkdownDraft('sub//notes.md', SESSION);
});

// ── Site 3: desktop artifact-tracker trackArtifact (same root cause) ────────

function loadTauriTracker(state, cache) {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(readSource('shared/bridge-shared-helpers.js'), ctx, {
    filename: 'shared/bridge-shared-helpers.js',
  });
  vm.runInContext(readSource('platform/tauri/bridge/artifact-tracker.js'), ctx, {
    filename: 'platform/tauri/bridge/artifact-tracker.js',
  });
  const rekeyCalls = attachRekeyHook(ctx, cache);
  const factory = ctx.window.__PINVOU_TAURI_BRIDGE_FEATURES__['artifact-tracker'];
  const tracker = factory({
    state,
    notify: () => {},
    invoke: async () => null,
    isScheduledRunSession: () => false,
  });
  return { tracker, rekeyCalls };
}

test('round-31 finding 2: desktop trackArtifact must not move a draft across different files', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub/notes.md', basename: 'notes.md' }],
  };
  const rootNotes = `${WORKSPACE_ROOT}/notes.md`;
  const { tracker, rekeyCalls } = loadTauriTracker(state, cache);
  // Desktop editors register drafts under the unscoped relative key.
  cache.rememberMarkdownDraft('sub/notes.md', SUB_DRAFT, BASELINE);

  tracker.trackArtifact(rootNotes);

  assert.ok(
    !rekeyCalls.some(([from, to]) => from === 'sub/notes.md' && to === rootNotes),
    'the desktop tracker must not move the record to a different file’s key',
  );
  assert.equal(cache.peekRestorableMarkdownDraft(rootNotes, BASELINE), undefined);
  assert.equal(cache.peekRestorableMarkdownDraft('sub/notes.md', BASELINE), SUB_DRAFT);
  cache.discardMarkdownDraft('sub/notes.md');
});

test('round-31 finding 2 control: desktop trackArtifact still rekeys the same file', () => {
  const cache = freshCache();
  const state = {
    activeSessionId: SESSION,
    artifacts: [{ path: 'sub/notes.md', basename: 'notes.md' }],
  };
  const sameFile = `${WORKSPACE_ROOT}/sub/notes.md`;
  const { tracker, rekeyCalls } = loadTauriTracker(state, cache);
  cache.rememberMarkdownDraft('sub/notes.md', SUB_DRAFT, BASELINE);

  tracker.trackArtifact(sameFile);

  assert.ok(
    rekeyCalls.some(([from, to]) => from === 'sub/notes.md' && to === sameFile),
  );
  assert.equal(cache.peekRestorableMarkdownDraft(sameFile, BASELINE), SUB_DRAFT);
  cache.discardMarkdownDraft(sameFile);
});

// ── Site 4: shared mergeHydratedArtifacts (same root cause at load time) ────

test('round-31 finding 2: hydration merge must not move a draft across different files', () => {
  const cache = freshCache();
  const state = { activeSessionId: SESSION };
  const { shared } = loadShared(state, [], 'web');
  const rootNotes = `${WORKSPACE_ROOT}/notes.md`;
  // The merge site's rekey historically passed no scope, so the desktop-form
  // unscoped record is the shape it can move today (and the wrong-file shape
  // this pin forbids).
  cache.rememberMarkdownDraft('sub/notes.md', SUB_DRAFT, BASELINE);

  shared.mergeHydratedArtifacts(
    [{ path: 'sub/notes.md', basename: 'notes.md' }],
    [{ path: rootNotes, basename: 'notes.md' }],
    SESSION,
  );

  assert.equal(
    cache.peekRestorableMarkdownDraft(rootNotes, BASELINE),
    undefined,
    'the hydration merge must not adopt the sub file’s draft for the root file',
  );
  assert.equal(cache.peekRestorableMarkdownDraft('sub/notes.md', BASELINE), SUB_DRAFT);
  cache.discardMarkdownDraft('sub/notes.md');
});

test('round-31 finding 2 control: hydration merge still rekeys the same file', () => {
  const cache = freshCache();
  const state = { activeSessionId: SESSION };
  const sameFile = `${WORKSPACE_ROOT}/sub/notes.md`;
  const { shared } = loadShared(state, [], 'web');
  cache.rememberMarkdownDraft('sub/notes.md', SUB_DRAFT, BASELINE);

  shared.mergeHydratedArtifacts(
    [{ path: 'sub/notes.md', basename: 'notes.md' }],
    [{ path: sameFile, basename: 'notes.md' }],
    SESSION,
  );

  assert.equal(cache.peekRestorableMarkdownDraft(sameFile, BASELINE), SUB_DRAFT);
  cache.discardMarkdownDraft(sameFile);
  // The scoped web form migrates too once the merge site passes the session
  // scope (same contract as reconcileArtifacts).
  cache.rememberMarkdownDraft('sub/notes.md', SUB_DRAFT, BASELINE, { id: 7 }, SESSION);
  shared.mergeHydratedArtifacts(
    [{ path: 'sub/notes.md', basename: 'notes.md' }],
    [{ path: sameFile, basename: 'notes.md' }],
    SESSION,
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft(sameFile, BASELINE),
    SUB_DRAFT,
    'the scoped record migrates with the session scope',
  );
  assert.equal(
    cache.peekRestorableMarkdownDraft('sub/notes.md', BASELINE, SESSION),
    undefined,
    'the scoped relative key does not keep a stale duplicate',
  );
  cache.discardMarkdownDraft(sameFile);
});
