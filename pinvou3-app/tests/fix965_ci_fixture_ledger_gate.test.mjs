import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const gateScript = fileURLToPath(new URL('../../scripts/ci/check_fixture_ledger.mjs', import.meta.url));

function makeSandbox(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-gate-test-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }));
  const ledger = path.join(root, 'ledger');
  const fixtureRoot = path.join(root, 'fixtures');
  fs.mkdirSync(ledger);
  fs.mkdirSync(fixtureRoot);
  const diffFile = path.join(root, 'diff-paths.txt');
  fs.writeFileSync(diffFile, 'pinvou3-app/src/features/knowledge/panel.js\n');
  return { root, ledger, fixtureRoot, diffFile };
}

function runGate(sandbox, mode, overrides = {}) {
  const env = {
    PINVOU_CI_RESOURCE_LEDGER: sandbox.ledger,
    PINVOU_CI_FIXTURE_ROOT: sandbox.fixtureRoot,
    EXPECTED_PINVOU_CI_RESOURCE_LEDGER: sandbox.ledger,
    EXPECTED_PINVOU_CI_FIXTURE_ROOT: sandbox.fixtureRoot,
    BASE_SHA: 'base-sha',
    HEAD_SHA: 'head-sha',
    ...overrides,
  };
  for (const key of Object.keys(env)) {
    if (env[key] === undefined || env[key] === null) delete env[key];
  }
  // Windows regression guard (round-6 review): the diff selection must not
  // depend on an extensionless `git` shim on PATH — native Windows Node
  // skips it and runs the real Git, which cannot resolve the synthetic
  // BASE_SHA/HEAD_SHA revisions. The gate accepts injected diff paths so
  // every platform reaches the same selection deterministically; production
  // CI never sets the injection variable and keeps computing the real
  // base..head diff.
  env.PINVOU_CI_GATE_DIFF_PATHS = fs.readFileSync(sandbox.diffFile, 'utf8');
  return spawnSync(process.execPath, [gateScript, mode], { env, encoding: 'utf8', timeout: 15_000 });
}

function writeReceipt(sandbox, id, body = { schema: 1, state: 'released' }) {
  const content = typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
  fs.writeFileSync(path.join(sandbox.ledger, `${id}.json`), content);
}

function writeBrowserEvidence(sandbox, slot = 1, { events = 5, summaryRaw, ndjson, dom } = {}) {
  const directory = path.join(sandbox.ledger, 'browser-diagnostics', `browser-${slot}`);
  fs.mkdirSync(directory, { recursive: true });
  const summary = summaryRaw ?? JSON.stringify({ schema: 1, events });
  fs.writeFileSync(path.join(directory, 'summary.txt'), summary);
  if (ndjson !== undefined) {
    fs.writeFileSync(path.join(directory, 'events.ndjson'), ndjson);
  } else {
    fs.writeFileSync(path.join(directory, 'events.ndjson'), '{"type":"console"}\n{"type":"request"}\n');
  }
  if (dom !== undefined) {
    fs.writeFileSync(path.join(directory, 'page-2.dom.txt'), dom);
  }
}

// Models the workflow invariant that the after-test gate run precedes the
// smoke steps and records the phase boundary: `directories` names the
// unit-test phase bundles, so an empty list means every accumulated
// browser-* directory was produced by the smoke phase.
function writePhaseSnapshot(sandbox, directories = []) {
  const diagnosticsRoot = path.join(sandbox.ledger, 'browser-diagnostics');
  fs.mkdirSync(diagnosticsRoot, { recursive: true });
  fs.writeFileSync(
    path.join(diagnosticsRoot, 'phase-after-test.json'),
    `${JSON.stringify({ schema: 1, phase: 'after-test', directories }, null, 2)}\n`,
  );
}

test('after-test accepts released schema 1 receipts, an empty fixture root and ignores .claims/non-json', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  writeReceipt(sandbox, 'b', { schema: 1, state: 'released', owner: 'token-1' });
  fs.mkdirSync(path.join(sandbox.ledger, '.claims'));
  writeReceipt({ ledger: path.join(sandbox.ledger, '.claims') }, 'claim', { schema: 1, state: 'registered' });
  fs.writeFileSync(path.join(sandbox.ledger, 'notes.ndjson'), '{"not":"a receipt"}\n');
  fs.writeFileSync(path.join(sandbox.ledger, 'summary.txt'), 'not json');

  const result = runGate(sandbox, 'after-test');
  assert.equal(result.status, 0, result.stderr);
});

test('after-test tolerates zero browser-diagnostics dirs but rejects any present invalid browser-* dir', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  assert.equal(runGate(sandbox, 'after-test').status, 0);

  const browserDir = path.join(sandbox.ledger, 'browser-diagnostics', 'browser-1');
  fs.mkdirSync(browserDir, { recursive: true });
  fs.writeFileSync(path.join(browserDir, 'summary.txt'), 'x');
  assert.equal(runGate(sandbox, 'after-test').status, 1);

  fs.writeFileSync(path.join(browserDir, 'summary.txt'), JSON.stringify({ schema: 1, events: 0 }));
  assert.equal(runGate(sandbox, 'after-test').status, 1);
});

test('after-test rejects non-released, non-object, corrupt, or wrong-schema receipts', (t) => {
  for (const state of ['registered', 'unconfirmed', 'retained', 'closed', 'weird', '<missing>']) {
    const sandbox = makeSandbox(t);
    writeReceipt(sandbox, 'ok');
    const body = state === '<missing>' ? { schema: 1 } : { schema: 1, state };
    writeReceipt(sandbox, 'bad', body);
    const result = runGate(sandbox, 'after-test');
    assert.equal(result.status, 1, `state ${state} must fail`);
    assert.ok(result.stderr.includes('bad.json'), result.stderr);
  }

  for (const badBody of ['[1]', 'null', '', '0-byte', '{"broken":', 'not json']) {
    const sandbox = makeSandbox(t);
    writeReceipt(sandbox, 'ok');
    writeReceipt(sandbox, 'corrupt', badBody === '0-byte' ? '' : badBody);
    assert.equal(runGate(sandbox, 'after-test').status, 1, `receipt body ${JSON.stringify(badBody)} must fail`);
  }

  const missingSchema = makeSandbox(t);
  writeReceipt(missingSchema, 'a', { state: 'released' });
  assert.equal(runGate(missingSchema, 'after-test').status, 1);
});

test('after-test fails on empty ledger and leftover fixture files', (t) => {
  const emptyLedger = makeSandbox(t);
  assert.equal(runGate(emptyLedger, 'after-test').status, 1);

  const leftover = makeSandbox(t);
  writeReceipt(leftover, 'a');
  fs.writeFileSync(path.join(leftover.fixtureRoot, 'leftover.txt'), 'x');
  assert.equal(runGate(leftover, 'after-test').status, 1);

  const leftoverDir = makeSandbox(t);
  writeReceipt(leftoverDir, 'a');
  fs.mkdirSync(path.join(leftoverDir.fixtureRoot, 'pinvou-vite-leak'));
  assert.equal(runGate(leftoverDir, 'after-test').status, 1);
});

test('after-test rejects a symlinked receipt entry when the host can create symlinks', (t) => {
  // Split from the leftover assertions above (round-16 review P2): a default
  // (file-type) symlink needs file-symlink privileges on Windows, and an
  // unconditional symlinkSync threw EPERM there before the gate or the other
  // assertions ever ran. The privilege unavailable path skips only this
  // case; the rest of the default suite stays active on every platform.
  const symlinkLedger = makeSandbox(t);
  writeReceipt(symlinkLedger, 'a');
  const outside = path.join(symlinkLedger.root, 'outside.json');
  fs.writeFileSync(outside, JSON.stringify({ schema: 1, state: 'released' }));
  try {
    fs.symlinkSync(outside, path.join(symlinkLedger.ledger, 'link.json'));
  } catch (error) {
    if (['EPERM', 'EACCES', 'ENOTSUP', 'EOPNOTSUPP', 'UNKNOWN'].includes(error?.code)) {
      t.skip(`file symlink privileges unavailable on this host (${error?.code}); the symlink guard is covered on privilege-capable platforms`);
      return;
    }
    throw error;
  }
  assert.equal(runGate(symlinkLedger, 'after-test').status, 1);
});

test('gate fails on missing, relative or non-matching expected env paths', (t) => {
  for (const key of ['PINVOU_CI_RESOURCE_LEDGER', 'PINVOU_CI_FIXTURE_ROOT']) {
    const missing = makeSandbox(t);
    writeReceipt(missing, 'a');
    assert.equal(runGate(missing, 'after-test', { [key]: undefined }).status, 1);
    assert.equal(runGate(missing, 'after-test', { [key]: 'relative/path' }).status, 1);
    assert.equal(runGate(missing, 'after-test', { [key]: path.join(missing.root, 'wrong-dir') }).status, 1);
  }
  const missingExpected = makeSandbox(t);
  writeReceipt(missingExpected, 'a');
  assert.equal(runGate(missingExpected, 'after-test', { EXPECTED_PINVOU_CI_RESOURCE_LEDGER: undefined }).status, 1);
  assert.equal(runGate(missingExpected, 'after-test', { EXPECTED_PINVOU_CI_FIXTURE_ROOT: undefined }).status, 1);
});

test('browser evidence requires a JSON summary with numeric events >= 0 and real NDJSON or DOM snapshot content', (t) => {
  for (const mode of ['after-test', 'after-smoke']) {
    // The after-smoke leg models the workflow state after the after-test
    // gate recorded the phase boundary: no unit-phase bundles, so every
    // accumulated directory was produced by the smoke phase.
    const fresh = () => {
      const sandbox = makeSandbox(t);
      writeReceipt(sandbox, 'a');
      if (mode === 'after-smoke') writePhaseSnapshot(sandbox);
      return sandbox;
    };

    const garbage = fresh();
    writeBrowserEvidence(garbage, 1, { summaryRaw: 'x' });
    assert.equal(runGate(garbage, mode).status, 1, `${mode} must reject 1-byte summary`);

    const zeroEvents = fresh();
    writeBrowserEvidence(zeroEvents, 1, { events: 0, ndjson: '' });
    assert.equal(runGate(zeroEvents, mode).status, 1, `${mode} must reject events: 0`);

    const onlySummary = fresh();
    const dir = path.join(onlySummary.ledger, 'browser-diagnostics', 'browser-1');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, 'summary.txt'), JSON.stringify({ schema: 1, events: 3 }));
    assert.equal(runGate(onlySummary, mode).status, 1, `${mode} must reject summary-only evidence`);

    const badNdjson = fresh();
    writeBrowserEvidence(badNdjson, 1, { ndjson: '{bad line}\n' });
    assert.equal(runGate(badNdjson, mode).status, 1, `${mode} must reject unparseable events.ndjson`);

    const zeroEventsWithEvidence = fresh();
    writeBrowserEvidence(zeroEventsWithEvidence, 1, { events: 0, ndjson: '{"type":"page"}\n' });
    assert.equal(runGate(zeroEventsWithEvidence, mode).status, 0, `${mode} must accept events: 0 summary with valid NDJSON evidence`);

    const zeroEventsWithDom = fresh();
    writeBrowserEvidence(zeroEventsWithDom, 1, { events: 0, ndjson: '', dom: '<main>snapshot</main>' });
    assert.equal(runGate(zeroEventsWithDom, mode).status, 0, `${mode} must accept events: 0 summary with a DOM snapshot`);

    const garbageSummaryWithNdjson = fresh();
    writeBrowserEvidence(garbageSummaryWithNdjson, 1, { summaryRaw: 'x' });
    assert.equal(runGate(garbageSummaryWithNdjson, mode).status, 1, `${mode} must reject non-JSON summary even with NDJSON present`);
  }
});

test('after-smoke requires at least one browser-* dir with full evidence and clean receipts/root', (t) => {
  const noBrowsers = makeSandbox(t);
  writeReceipt(noBrowsers, 'a');
  const emptyResult = runGate(noBrowsers, 'after-smoke');
  assert.equal(emptyResult.status, 1);
  assert.match(emptyResult.stderr, /browser-\*/u);

  const happy = makeSandbox(t);
  writeReceipt(happy, 'a');
  writeReceipt(happy, 'b');
  writePhaseSnapshot(happy);
  writeBrowserEvidence(happy, 1, { events: 5, ndjson: '{"type":"console"}\n{"type":"pageerror"}\n', dom: '<h1>page</h1>' });
  const happyResult = runGate(happy, 'after-smoke');
  assert.equal(happyResult.status, 0, happyResult.stderr);

  const domOnlyEvidence = makeSandbox(t);
  writeReceipt(domOnlyEvidence, 'a');
  writePhaseSnapshot(domOnlyEvidence);
  writeBrowserEvidence(domOnlyEvidence, 1, { events: 2, ndjson: '', dom: '<main>ok</main>' });
  assert.equal(runGate(domOnlyEvidence, 'after-smoke').status, 0);

  const leakedAfterSmoke = makeSandbox(t);
  writeReceipt(leakedAfterSmoke, 'a', { schema: 1, state: 'unconfirmed' });
  writePhaseSnapshot(leakedAfterSmoke);
  writeBrowserEvidence(leakedAfterSmoke, 1);
  assert.equal(runGate(leakedAfterSmoke, 'after-smoke').status, 1);

  const leftoverAfterSmoke = makeSandbox(t);
  writeReceipt(leftoverAfterSmoke, 'a');
  writePhaseSnapshot(leftoverAfterSmoke);
  fs.writeFileSync(path.join(leftoverAfterSmoke.fixtureRoot, 'smoke-leak'), 'x');
  writeBrowserEvidence(leftoverAfterSmoke, 1);
  assert.equal(runGate(leftoverAfterSmoke, 'after-smoke').status, 1);
});

test('after-smoke passes a successful retry whose own bundle is complete despite an earlier summary-only attempt bundle', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  // Both attempt bundles belong to the smoke phase.
  writePhaseSnapshot(sandbox);
  // Attempt 1 stopped before any diagnostic event was available (for example
  // a browser disconnect takes the skip-capture close path), leaving the
  // summary-only bundle diagnostic writers never remove.
  writeBrowserEvidence(sandbox, 1, { events: 0, ndjson: '' });
  // The retry launched its own browser, left complete evidence, and closed
  // its receipts; the gate must judge this final state green.
  writeBrowserEvidence(sandbox, 2, { events: 5, ndjson: '{"type":"console"}\n{"type":"pageerror"}\n', dom: '<h1>retry</h1>' });
  const retry = runGate(sandbox, 'after-smoke');
  assert.equal(retry.status, 0, retry.stderr);
  assert.ok(retry.stderr.includes('::warning::') && retry.stderr.includes('browser-1'),
    'the partial earlier bundle must stay visible as a warning for investigation');
});

test('after-smoke still rejects a genuinely evidence-less final state (no complete bundle at all)', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  writePhaseSnapshot(sandbox);
  writeBrowserEvidence(sandbox, 1, { events: 0, ndjson: '' });
  writeBrowserEvidence(sandbox, 2, { summaryRaw: 'x' });
  const result = runGate(sandbox, 'after-smoke');
  assert.equal(result.status, 1, 'with zero complete bundles every partial bundle stays a hard failure');
  assert.match(result.stderr, /no valid browser-\* evidence/u);
  assert.match(result.stderr, /browser diagnostic directory browser-1/u);
  assert.match(result.stderr, /browser diagnostic directory browser-2/u);
});

test('after-smoke allows zero browser-* dirs only when selected smokes are raw-only, never on missing BASE/HEAD', (t) => {
  const rawOnly = makeSandbox(t);
  writeReceipt(rawOnly, 'a');
  fs.writeFileSync(rawOnly.diffFile, 'remote-control-relay/server.js\n');
  const rawResult = runGate(rawOnly, 'after-smoke');
  assert.equal(rawResult.status, 0, rawResult.stderr);
  assert.match(rawResult.stdout, /evidence required: false/u);

  const rawOnlyLeak = makeSandbox(t);
  writeReceipt(rawOnlyLeak, 'a', { schema: 1, state: 'retained' });
  fs.writeFileSync(rawOnlyLeak.diffFile, 'remote-control-relay/server.js\n');
  assert.equal(runGate(rawOnlyLeak, 'after-smoke').status, 1);

  const wrappedSelection = makeSandbox(t);
  writeReceipt(wrappedSelection, 'a');
  fs.writeFileSync(wrappedSelection.diffFile, 'remote-control-relay/server.js\npinvou3-app/src/features/knowledge/panel.js\n');
  const wrappedResult = runGate(wrappedSelection, 'after-smoke');
  assert.equal(wrappedResult.status, 1, 'mixed raw+wrapped selection with zero browser dirs must fail');
  assert.match(wrappedResult.stderr, /browser-\*/u);

  const missingBase = runGate(rawOnly, 'after-smoke', { BASE_SHA: '' });
  assert.equal(missingBase.status, 1, 'missing BASE_SHA must fail closed');
  const missingHead = runGate(rawOnly, 'after-smoke', { HEAD_SHA: undefined });
  assert.equal(missingHead.status, 1, 'missing HEAD_SHA must fail closed');
});

test('after-test records the smoke phase boundary snapshot for the after-smoke gate', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  writeBrowserEvidence(sandbox, 1);
  writeBrowserEvidence(sandbox, 2);
  assert.equal(runGate(sandbox, 'after-test').status, 0);
  const snapshotPath = path.join(sandbox.ledger, 'browser-diagnostics', 'phase-after-test.json');
  const snapshot = JSON.parse(fs.readFileSync(snapshotPath, 'utf8'));
  assert.equal(snapshot.schema, 1);
  assert.equal(snapshot.phase, 'after-test');
  assert.deepEqual(snapshot.directories, ['browser-1', 'browser-2'],
    'the snapshot must name exactly the unit-test phase bundles');
});

test('complete unit bundle plus partial-only smoke evidence still fails the after-smoke gate', (t) => {
  // Round-6 review P2: validDirs used to count every accumulated directory,
  // so the earlier unit-test bundle alone converted partial-only smoke
  // evidence into warnings and contradicted the workflow requirement for
  // real smoke browser diagnostics.
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  writeBrowserEvidence(sandbox, 1);
  assert.equal(runGate(sandbox, 'after-test').status, 0, 'the unit phase itself must be green');

  writeBrowserEvidence(sandbox, 2, { events: 0, ndjson: '' });
  writeBrowserEvidence(sandbox, 3, { summaryRaw: 'x' });
  const result = runGate(sandbox, 'after-smoke');
  assert.equal(result.status, 1, 'unit-phase evidence must not satisfy the smoke phase');
  assert.match(result.stderr, /no valid browser-\* evidence/u);
  assert.match(result.stderr, /browser diagnostic directory browser-2/u);
  assert.match(result.stderr, /browser diagnostic directory browser-3/u);
});

test('a successful smoke retry passes beside a unit bundle and warns only for its own partial attempt', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  writeBrowserEvidence(sandbox, 1);
  assert.equal(runGate(sandbox, 'after-test').status, 0);

  writeBrowserEvidence(sandbox, 2, { events: 0, ndjson: '' });
  writeBrowserEvidence(sandbox, 3, { events: 5, ndjson: '{"type":"console"}\n{"type":"pageerror"}\n', dom: '<h1>retry</h1>' });
  const result = runGate(sandbox, 'after-smoke');
  assert.equal(result.status, 0, result.stderr);
  assert.ok(result.stderr.includes('::warning::') && result.stderr.includes('browser-2'),
    'the partial smoke attempt must stay visible as a warning for investigation');
  assert.ok(!result.stderr.includes('browser-1'),
    'the unit-phase bundle must not be reported as a partial smoke bundle');
});

test('a corrupt after-test phase snapshot fails the after-smoke gate closed', (t) => {
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  writeBrowserEvidence(sandbox, 1);
  assert.equal(runGate(sandbox, 'after-test').status, 0);

  fs.writeFileSync(path.join(sandbox.ledger, 'browser-diagnostics', 'phase-after-test.json'), '{"broken":');
  writeBrowserEvidence(sandbox, 2);
  const result = runGate(sandbox, 'after-smoke');
  assert.equal(result.status, 1, 'a lost phase boundary must fail closed instead of trusting every bundle');
  assert.match(result.stderr, /phase boundary/u);
});

test('a missing after-test phase snapshot fails the after-smoke gate closed when smoke evidence is required', (t) => {
  // The exact pre-b7f03141e weakness on the missing-snapshot path: with no
  // recorded boundary every accumulated bundle was judged smoke-phase, so a
  // stale complete unit-test bundle alone satisfied the smoke evidence
  // requirement. The gate must fail closed instead.
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  // A complete bundle left over from an earlier phase and no
  // browser-diagnostics/phase-after-test.json: the old behavior judged this
  // single bundle smoke-phase and passed the gate.
  writeBrowserEvidence(sandbox, 1);
  const result = runGate(sandbox, 'after-smoke');
  assert.equal(result.status, 1, 'unit-phase evidence must not satisfy the smoke phase when the boundary was never recorded');
  assert.match(result.stderr, /phase snapshot missing; cannot scope smoke evidence/u);
});

test('after-smoke without wrapped smokes stays permissive when the phase snapshot is missing', (t) => {
  // Documents the intentional fail-safe: a job whose selected smokes are
  // raw-only never requires smoke evidence, so an absent snapshot (for
  // example a runner that skipped the after-test gate) must not fail it.
  const sandbox = makeSandbox(t);
  writeReceipt(sandbox, 'a');
  fs.writeFileSync(sandbox.diffFile, 'remote-control-relay/server.js\n');
  const result = runGate(sandbox, 'after-smoke');
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /evidence required: false/u);
});
