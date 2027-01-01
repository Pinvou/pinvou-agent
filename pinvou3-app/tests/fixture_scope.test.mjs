import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import {
  DEFAULT_CLOSE_TIMEOUT_MS,
  FixtureScope,
  fixtureScope,
  MAX_CLOSE_TIMEOUT_MS,
  OWNED_DIRECTORY_REMOVAL,
  ownedDirectory,
} from './helpers/fixture-scope.mjs';

const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
const browserFixtureModule = new URL('./helpers/browser-fixture.mjs', import.meta.url).href;

// Child probes deliberately fail, stall, or force-exit with non-released
// receipts: never let them inherit an ambient PINVOU_CI_RESOURCE_LEDGER or
// PINVOU_CI_FIXTURE_ROOT. Each gets its own temp ledger and fixture root that
// are retired via t.after after assertions inspect them.
function probeEnv(t, overrides = {}) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-probe-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const ledger = path.join(directory, 'ledger');
  const fixtureRoot = path.join(directory, 'fixtures');
  fs.mkdirSync(ledger);
  fs.mkdirSync(fixtureRoot);
  return {
    directory,
    ledger,
    fixtureRoot,
    env: {
      ...process.env,
      ...overrides,
      PINVOU_CI_RESOURCE_LEDGER: ledger,
      PINVOU_CI_FIXTURE_ROOT: fixtureRoot,
    },
  };
}

async function signalProbe(t, { failure = false, primary = 0, signal = 'SIGTERM', blockedVerification = false, earlierFailure = false } = {}) {
  const { ledger, env } = probeEnv(t);
  const source = `
    import fs from 'node:fs';
    import path from 'node:path';
    ${blockedVerification ? `const realTimer = globalThis.setTimeout; globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 30_000 ? 25 : ms, ...args);` : ''}
    const { fixtureScope } = await import(${JSON.stringify(scopeModule)});
    fixtureScope.register({ kind: 'probe', id: 'signal',
      close() { ${failure ? `throw new Error('controlled signal close failure');` : ''} },
      verify: ${blockedVerification ? '() => new Promise(() => {})' : '() => true'},
      remove() { fs.writeFileSync(path.join(process.env.PINVOU_CI_RESOURCE_LEDGER, 'removed'), 'confirmed'); },
    });
    ${earlierFailure ? `fixtureScope.register({kind:'probe', id:'earlier-failure', close(){throw new Error('earlier close diagnostic');}});` : ''}
    process.exitCode = ${primary};
    setInterval(() => {}, 1000);
    if (process.platform === 'win32') process.emit(${JSON.stringify(signal)});
    else process.kill(process.pid, ${JSON.stringify(signal)});
  `;
  const result = await new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ['--input-type=module', '--eval', source], {
      env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    let output = '';
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; child.kill('SIGKILL'); }, 10_000);
    child.stdout.on('data', chunk => { output += chunk; });
    child.stderr.on('data', chunk => { output += chunk; });
    child.once('error', error => { clearTimeout(timer); reject(error); });
    child.once('close', (code, exitSignal) => {
      clearTimeout(timer);
      if (timedOut) reject(new Error('actual fixture signal handler failed to exit within its test budget'));
      else resolve({ code, exitSignal, output });
    });
  });
  return { ...result, receipt: JSON.parse(fs.readFileSync(path.join(ledger, 'signal.json'))),
    earlierReceipt: earlierFailure ? JSON.parse(fs.readFileSync(path.join(ledger, 'earlier-failure.json'))) : undefined,
    removed: fs.existsSync(path.join(ledger, 'removed')) };
}

test('successful SIGTERM and SIGINT cleanup exits even with another active handle', async t => {
  for (const [signal, code] of [['SIGTERM', 143], ['SIGINT', 130]]) {
    const result = await signalProbe(t, { signal });
    assert.equal(result.code, code);
    assert.equal(result.receipt.state, 'released');
    assert.equal(result.removed, true);
  }
});

test('failed signal cleanup exits and keeps the original failure and unfinished receipt', async t => {
  for (const primary of [0, 7]) {
    const result = await signalProbe(t, { failure: true, primary });
    assert.equal(result.code, primary || 1);
    assert.match(result.output, /controlled signal close failure/);
    assert.equal(result.receipt.state, 'unconfirmed');
    assert.equal(result.removed, false);
  }
});

test('signal watchdog bounds a blocked verification without authorizing removal', async t => {
  // Only the watchdog clock is accelerated; the actual signal hook and exit run.
  // A blocked verify is bounded by either the verification deadline inside the
  // close or the signal watchdog behind it; both name the failure and neither
  // authorizes the remove.
  const result = await signalProbe(t, { blockedVerification: true });
  assert.equal(result.code, 1);
  assert.match(result.output, /fixture (?:signal cleanup|probe shutdown verification) deadline exceeded/);
  assert.equal(result.receipt.state, 'registered');
  assert.equal(result.removed, false);
});

test('watchdog preserves an earlier close diagnostic when a later resource stalls', async t => {
  const result = await signalProbe(t, { blockedVerification: true, earlierFailure: true, primary: 7 });
  assert.equal(result.code, 7);
  assert.match(result.output, /earlier close diagnostic/);
  assert.match(result.output, /fixture signal cleanup deadline exceeded/);
  assert.equal(result.receipt.state, 'registered');
  assert.equal(result.earlierReceipt.state, 'unconfirmed');
  assert.equal(result.removed, false);
});

test('all resource closes precede directory retirement and repeated cleanup is idempotent', async () => {
  const scope = new FixtureScope();
  const calls = [];
  for (const id of ['one', 'two']) scope.register({ kind: 'probe', id, close: () => calls.push('close-' + id), remove: () => calls.push('remove-' + id) });
  await scope.close();
  await scope.close();
  assert.deepEqual(calls, ['close-two', 'close-one', 'remove-two', 'remove-one']);
  assert.throws(() => scope.register({ kind: 'probe', close() {} }), /closing/);
});

test('one failed close does not prevent other closes or healthy sibling retirement, and preserves the original error', async () => {
  const scope = new FixtureScope();
  const primary = new Error('controlled close failure');
  const calls = [];
  scope.register({ kind: 'probe', close: () => calls.push('other-close'), remove: () => calls.push('remove') });
  scope.register({ kind: 'probe', close: () => { throw primary; }, remove: () => calls.push('remove-failed-close') });
  await assert.rejects(scope.close(), error => error instanceof AggregateError && error.errors.includes(primary));
  assert.deepEqual(calls, ['other-close', 'remove']);
});

test('a close return without its acknowledgement does not authorize deletion', async () => {
  const scope = new FixtureScope();
  let removed = false;
  scope.register({ kind: 'probe', close() {}, verify: () => false, remove: () => { removed = true; } });
  await assert.rejects(scope.close(), /did not become clean/);
  assert.equal(removed, false);
});

test('the shared close deadline leaves headroom for a real browser shutdown and stays bounded', () => {
  // A measured real browser.close() took 10.5s, so a 10s shared budget
  // deterministically burned the whole deadline and filed an unconfirmed
  // receipt. The default must stay strictly more permissive than that.
  assert.ok(DEFAULT_CLOSE_TIMEOUT_MS >= 30_000, `shared close deadline is ${DEFAULT_CLOSE_TIMEOUT_MS}ms`);
  assert.ok(MAX_CLOSE_TIMEOUT_MS >= DEFAULT_CLOSE_TIMEOUT_MS);
  assert.ok(MAX_CLOSE_TIMEOUT_MS <= 600_000, 'an override must never make a leak unbounded');
});

test('a stalled close is bounded by its own deadline and authorizes no removal', async () => {
  const scope = new FixtureScope();
  let removed = false;
  scope.register({
    kind: 'probe', id: 'bounded', closeTimeoutMs: 25,
    close: () => new Promise(() => {}), remove: () => { removed = true; },
  });
  const started = performance.now();
  await assert.rejects(scope.close(), error => error instanceof AggregateError
    && error.errors.some(inner => /fixture probe close deadline exceeded/u.test(inner.message)));
  assert.ok(performance.now() - started < 5_000, 'the per-resource deadline must bound the close');
  assert.equal(removed, false);
});

test('an out-of-range per-resource close deadline is rejected at registration', () => {
  const scope = new FixtureScope();
  for (const closeTimeoutMs of [0, -1, 1.5, MAX_CLOSE_TIMEOUT_MS + 1, '30000']) {
    assert.throws(() => scope.register({ kind: 'probe', close() {}, closeTimeoutMs }),
      /invalid fixture resource registration/u);
  }
});

test('owned directory retirement tolerates an already-gone path and is idempotent', () => {
  const directory = ownedDirectory('already-gone');
  // Retired behind the owner's back: the identity guard must not throw ENOENT
  // before force can tolerate it.
  fs.rmSync(directory.path, { recursive: true, force: true });
  assert.equal(fs.existsSync(directory.path), false);
  assert.doesNotThrow(() => directory.remove());
  const second = ownedDirectory('idempotent');
  second.remove();
  assert.equal(fs.existsSync(second.path), false);
  assert.doesNotThrow(() => second.remove());
});

test('a replaced owned directory path is still refused', () => {
  const directory = ownedDirectory('replaced');
  fs.rmSync(directory.path, { recursive: true, force: true });
  fs.mkdirSync(directory.path);
  // dev/ino alone cannot carry this leg on ext4 (the freed inode is reused by
  // the immediately recreated directory); the creation-time sentinel file is
  // what detects the replacement on every filesystem.
  assert.throws(() => directory.remove(), /owned fixture directory identity changed/u);
  fs.rmSync(directory.path, { recursive: true, force: true });
});

test('a tampered sentinel content is refused even when the inode matches', () => {
  const directory = ownedDirectory('tampered');
  fs.writeFileSync(path.join(directory.path, '.pinvou-owned-sentinel'), 'not-the-creation-token');
  assert.throws(() => directory.remove(), /owned fixture directory identity changed/u);
  fs.rmSync(directory.path, { recursive: true, force: true });
});

test('a missing sentinel file is still an identity failure', () => {
  // ENOENT on the sentinel is the inode-reuse replacement shape, so it must
  // never be tolerated the way transient Windows lock codes are.
  const directory = ownedDirectory('missing-sentinel');
  fs.rmSync(path.join(directory.path, '.pinvou-owned-sentinel'));
  assert.throws(() => directory.remove(), /owned fixture directory identity changed/u);
  fs.rmSync(directory.path, { recursive: true, force: true });
});

test('a transient sentinel read error retries and then removes the directory', () => {
  // Windows watchers/indexers can hold the sentinel with EBUSY/EPERM for a
  // moment; the guard must not fail the run over a lock that clears.
  let attempts = 0;
  const directory = ownedDirectory('transient', { readFile: sentinelPath => {
    attempts += 1;
    if (attempts <= 2) {
      const error = new Error('locked');
      error.code = 'EBUSY';
      throw error;
    }
    return fs.readFileSync(sentinelPath, 'utf8');
  } });
  fs.writeFileSync(path.join(directory.path, 'keep.txt'), 'keep');
  directory.remove();
  assert.equal(fs.existsSync(directory.path), false);
  assert.ok(attempts >= 3, `expected retries before success, got ${attempts}`);
});

test('a persistently locked sentinel leaves the directory in place without failing', () => {
  // Deleting a directory whose identity could not be re-verified is exactly
  // what the guard exists to prevent: the removal is skipped with a warning
  // and the files stay, instead of failing the scope close.
  const directory = ownedDirectory('locked', { readFile: () => {
    const error = new Error('locked');
    error.code = 'EBUSY';
    throw error;
  } });
  const file = path.join(directory.path, 'keep.txt');
  fs.writeFileSync(file, 'keep');
  directory.remove();
  assert.equal(fs.existsSync(directory.path), true, 'unverifiable files must stay in place');
  assert.equal(fs.readFileSync(file, 'utf8'), 'keep');
  fs.rmSync(directory.path, OWNED_DIRECTORY_REMOVAL);
});

test('a real EACCES on the sentinel leaves the directory in place', { skip: (process.getuid?.() === 0 || process.platform === 'win32') && 'root can read a 000-mode file, and the Windows read-only attribute does not block reads, so EACCES cannot be exercised here' }, () => {
  const directory = ownedDirectory('eacces');
  const sentinel = path.join(directory.path, '.pinvou-owned-sentinel');
  fs.chmodSync(sentinel, 0o000);
  try {
    directory.remove();
  } finally {
    try { fs.chmodSync(sentinel, 0o644); } catch { /* removal may have skipped; handled below */ }
  }
  assert.equal(fs.existsSync(directory.path), true);
  fs.rmSync(directory.path, OWNED_DIRECTORY_REMOVAL);
});

test('an unconfirmed singleton cleanup at beforeExit never turns a green file red', t => {
  // beforeExit runs after every test result was reported, so a cleanup failure
  // must stay evidence on stderr instead of mutating the reported exit status.
  const probe = probeEnv(t);
  const file = path.join(probe.directory, 'before-exit.test.mjs');
  fs.writeFileSync(file, [
    "import test from 'node:test';",
    `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
    "test('passes', () => {});",
    "fixtureScope.register({ kind: 'probe', id: 'unconfirmed', close() {}, verify: () => false });",
  ].join('\n') + '\n');
  // The child must run as its own top-level runner: inheriting the parent
  // NODE_TEST_CONTEXT would turn it into a subtest and hide its report.
  const env = { ...probe.env };
  delete env.NODE_TEST_CONTEXT;
  const result = spawnSync(process.execPath, ['--test', file], { encoding: 'utf8', timeout: 60_000, env });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /pass 1/u);
  assert.doesNotMatch(result.stdout, /test failed/u);
  assert.equal(JSON.parse(fs.readFileSync(path.join(probe.ledger, 'unconfirmed.json'), 'utf8')).state, 'unconfirmed');
});

test('a tolerated browser launch failure keeps the process exit status', t => {
  const probe = probeEnv(t);
  const source = [
    `const { launchBrowser } = await import(${JSON.stringify(browserFixtureModule)});`,
    "try { await launchBrowser(async () => { throw new Error('controlled launch failure'); }); }",
    "catch (error) { console.log('TOLERATED:' + error.message); }",
    "console.log('EXIT_CODE_AFTER_CATCH:' + String(process.exitCode));",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 60_000, env: probe.env });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /TOLERATED:controlled launch failure/u);
  assert.match(result.stdout, /EXIT_CODE_AFTER_CATCH:undefined/u);
  assert.deepEqual(fs.readdirSync(probe.fixtureRoot), [], 'a failed launch retires its profile inside the probe fixture root');
  const receipts = fs.readdirSync(probe.ledger).filter(name => name.endsWith('.json'))
    .map(name => JSON.parse(fs.readFileSync(path.join(probe.ledger, name), 'utf8')));
  assert.deepEqual(receipts.map(receipt => receipt.state), ['released']);
});

test('the beforeExit cleanup path is bounded by its own deadline and exits non-zero when cleanup stalls', t => {
  // Only the watchdog clock is accelerated; the real beforeExit hook runs.
  // A deadline firing means cleanup did NOT complete: exiting 0 would turn a
  // stalled setup/teardown (e.g. a hung Vite setup that never ran a test) into
  // a false-green exit.
  const probe = probeEnv(t);
  const source = [
    "const realTimer = globalThis.setTimeout;",
    "globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 30_000 ? 25 : ms, ...args);",
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'stalled', closeTimeoutMs: 120_000, close() {}, verify: () => new Promise(() => {}) });",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  assert.equal(result.error, undefined, 'the beforeExit path must not hang');
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /fixture exit cleanup deadline exceeded/u);
  assert.match(result.stderr, /probe stalled/u);
});

test('a never-resolving close hits the configured exit deadline and overrides a zero exitCode', t => {
  const probe = probeEnv(t, { PINVOU_FIXTURE_EXIT_TIMEOUT_MS: '60' });
  const source = [
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'never-close', closeTimeoutMs: 120_000, close() { return new Promise(() => {}); }, verify: () => true });",
    "process.exitCode = 0;",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], {
    encoding: 'utf8', timeout: 20_000,
    env: probe.env,
  });
  assert.equal(result.error, undefined, 'the exit deadline override must fire without waiting 30s');
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /fixture exit cleanup deadline exceeded/u);
  assert.match(result.stderr, /probe never-close/u);
});

test('a failed beforeExit close re-arms the exit deadline behind a leaked handle', t => {
  // The close creates a listening server (which re-refs the loop) and then
  // rejects: the first exit deadline is cleared once the close settles, so
  // without the re-arm the leaked handle would hang the runner forever past
  // its reported verdict. The re-armed deadline must force-exit 1 with the
  // receipts retained.
  const probe = probeEnv(t);
  const source = [
    "const realTimer = globalThis.setTimeout;",
    "globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 30_000 ? 40 : ms, ...args);",
    "const net = (await import('node:net')).default;",
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'wedged', close() { const server = net.createServer(() => {}); server.listen(0); throw new Error('wedged close failure'); }, verify: () => true });",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  assert.equal(result.error, undefined, 'the re-armed exit deadline must fire instead of hanging');
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /fixture exit cleanup deadline exceeded/u);
  assert.match(result.stderr, /wedged close failure/u);
});

test('the registration backstop force-exits a process whose loop never drains', t => {
  // A leaked ref'd handle prevents beforeExit from ever firing, so the
  // exit/signal deadlines cannot cover this shape. The unref'd registration
  // backstop is the last resort; here only its clock is accelerated.
  const probe = probeEnv(t);
  const source = [
    "const realTimer = globalThis.setTimeout;",
    "globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 600_000 ? 50 : ms, ...args);",
    "const net = (await import('node:net')).default;",
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'never-closed', close() {}, verify: () => true });",
    "const server = net.createServer(() => {});",
    "server.listen(0);",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  assert.equal(result.error, undefined, 'the registration backstop must fire instead of hanging');
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /fixture registration backstop exceeded/u);
  assert.match(result.stderr, /never-closed/u);
});

test('the registration backstop actively tears down tracked resources before exiting non-zero', t => {
  const probe = probeEnv(t);
  const closeMarker = path.join(probe.directory, 'closed');
  const removeMarker = path.join(probe.directory, 'removed');
  const source = [
    "const realTimer = globalThis.setTimeout;",
    "globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 600_000 ? 50 : ms, ...args);",
    "const fs = (await import('node:fs')).default;",
    "const net = (await import('node:net')).default;",
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    `fixtureScope.register({ kind: 'probe', id: 'backstop-tracked', close() { fs.writeFileSync(${JSON.stringify(closeMarker)}, 'closed'); }, verify: () => true, remove() { fs.writeFileSync(${JSON.stringify(removeMarker)}, 'removed'); } });`,
    "const server = net.createServer(() => {});",
    "server.listen(0);",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  assert.equal(result.error, undefined, 'the registration backstop must force-exit rather than hang');
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /fixture registration backstop exceeded/u);
  assert.ok(fs.existsSync(closeMarker), 'backstop must run tracked close() before exiting');
  assert.ok(fs.existsSync(removeMarker), 'backstop must run tracked remove() before exiting');
});

test('a cleanly-closed scope never trips the registration backstop', t => {
  // close() never clears the registry, so a finished scope is only exempt
  // while the closing flag survives. The child closes cleanly and then keeps
  // the loop alive past the accelerated backstop with a ref'd timer: without
  // the closing-aware guard the backstop force-exits this healthy process.
  const probe = probeEnv(t);
  const source = [
    "const realTimer = globalThis.setTimeout;",
    "globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 600_000 ? 50 : ms, ...args);",
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'closed-clean', close() {}, verify: () => true });",
    "await fixtureScope.close();",
    "await new Promise((resolve) => setTimeout(resolve, 150));",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  assert.equal(result.error, undefined, 'a cleanly-closed scope must not trip the registration backstop');
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.doesNotMatch(result.stderr, /fixture registration backstop exceeded/u);
});

test('a hung verify is bounded by its own deadline on a plain close', t => {
  // The close race bounds close() only; the confirmation phase previously ran
  // unbounded, so an in-test close with a never-settling verify parked the
  // whole file. The verify deadline reuses the close budget.
  const probe = probeEnv(t);
  const source = [
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'stuck-verify', closeTimeoutMs: 50, close() {}, verify: () => new Promise(() => {}) });",
    "try {",
    "  await fixtureScope.close();",
    "  console.log('UNREACHABLE');",
    "} catch (error) {",
    "  const messages = (error.errors ?? [error]).map((e) => String(e?.message ?? e));",
    "  console.log('VERIFY-OUTCOME:' + messages.some((m) => /shutdown verification deadline exceeded/.test(m)));",
    "}",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 60_000, env: probe.env });
  assert.equal(result.error, undefined, 'a hung verify must be bounded, not park the file');
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /VERIFY-OUTCOME:true/u);
  assert.doesNotMatch(result.stdout, /UNREACHABLE/u);
});

test('a force-exited process still reports its unclosed fixture receipts', t => {
  // Every force-exit path skips beforeExit: the exit/signal deadlines below,
  // a runner giving up on a leaked ref'd handle, or an embedder calling
  // process.exit directly. Exit cannot await teardown, but the receipts must
  // stay loud instead of silently orphaning the resource and its temp state.
  const probe = probeEnv(t);
  const source = [
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    "fixtureScope.register({ kind: 'probe', id: 'never-closed-at-exit', close() {}, verify: () => true });",
    "process.exit(1);",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /fixture scope was never closed at exit/u);
  assert.match(result.stderr, /probe never-closed-at-exit/u);
});

test('stalling child probes write receipts and temp dirs only to their isolated probe dirs, never an ambient ledger or root', t => {
  const ambient = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ambient-sim-'));
  t.after(() => fs.rmSync(ambient, { recursive: true, force: true }));
  const ambientLedger = path.join(ambient, 'ledger');
  const ambientRoot = path.join(ambient, 'root');
  fs.mkdirSync(ambientLedger);
  fs.mkdirSync(ambientRoot);

  const previousLedger = process.env.PINVOU_CI_RESOURCE_LEDGER;
  const previousRoot = process.env.PINVOU_CI_FIXTURE_ROOT;
  process.env.PINVOU_CI_RESOURCE_LEDGER = ambientLedger;
  process.env.PINVOU_CI_FIXTURE_ROOT = ambientRoot;
  let probe;
  let result;
  try {
    // probeEnv spreads process.env (now carrying the simulated ambient
    // ledger/root) and then overrides both with per-probe temp directories.
    probe = probeEnv(t);
    const source = [
      "const realTimer = globalThis.setTimeout;",
      "globalThis.setTimeout = (fn, ms, ...args) => realTimer(fn, ms === 30_000 ? 25 : ms, ...args);",
      `const { fixtureScope, ownedDirectory } = await import(${JSON.stringify(scopeModule)});`,
      "const owned = ownedDirectory('probe-owned');",
      "fixtureScope.register({ kind: 'probe', id: 'stalled-probe', closeTimeoutMs: 120_000, close() {}, verify: () => new Promise(() => {}), remove: () => owned.remove() });",
    ].join('\n');
    result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], { encoding: 'utf8', timeout: 20_000, env: probe.env });
  } finally {
    if (previousLedger === undefined) delete process.env.PINVOU_CI_RESOURCE_LEDGER;
    else process.env.PINVOU_CI_RESOURCE_LEDGER = previousLedger;
    if (previousRoot === undefined) delete process.env.PINVOU_CI_FIXTURE_ROOT;
    else process.env.PINVOU_CI_FIXTURE_ROOT = previousRoot;
  }
  assert.equal(result.error, undefined, result.stderr);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.deepEqual(fs.readdirSync(ambientLedger), [], 'ambient ledger must receive zero files from the failing probe');
  assert.deepEqual(fs.readdirSync(ambientRoot), [], 'ambient fixture root must receive zero directories from the probe');
  const probeReceipt = JSON.parse(fs.readFileSync(path.join(probe.ledger, 'stalled-probe.json'), 'utf8'));
  assert.notEqual(probeReceipt.state, 'released', 'the isolated probe ledger captured the non-released receipt');
  assert.equal(fs.readdirSync(probe.fixtureRoot).length, 1, 'the probe fixture root held the probe directory');
});

test('PINVOU_CI_FIXTURE_ROOT redirects owned directories and rejects unsafe roots', t => {
  const root = ownedDirectory('fixture-root');
  t.after(() => root.remove());
  const previous = process.env.PINVOU_CI_FIXTURE_ROOT;
  try {
    const real = path.join(root.path, 'real');
    fs.mkdirSync(real);
    process.env.PINVOU_CI_FIXTURE_ROOT = real;
    const redirected = ownedDirectory('redirected');
    assert.ok(redirected.path.startsWith(real + path.sep), redirected.path);
    redirected.remove();

    const alias = path.join(root.path, 'alias');
    fs.symlinkSync(real, alias, process.platform === 'win32' ? 'junction' : 'dir');
    process.env.PINVOU_CI_FIXTURE_ROOT = alias;
    assert.throws(() => ownedDirectory('through-alias'), /PINVOU_CI_FIXTURE_ROOT/u);

    process.env.PINVOU_CI_FIXTURE_ROOT = 'relative-fixture-root';
    assert.throws(() => ownedDirectory('relative'), /PINVOU_CI_FIXTURE_ROOT/u);

    process.env.PINVOU_CI_FIXTURE_ROOT = path.join(root.path, 'missing');
    assert.throws(() => ownedDirectory('missing'), /PINVOU_CI_FIXTURE_ROOT/u);
  } finally {
    if (previous === undefined) delete process.env.PINVOU_CI_FIXTURE_ROOT;
    else process.env.PINVOU_CI_FIXTURE_ROOT = previous;
  }
});

test('an unset ledger and fixture root write nothing to disk', t => {
  const directory = ownedDirectory('no-write-probe');
  t.after(() => directory.remove());
  const fixtureRoot = path.join(directory.path, 'fixtures');
  fs.mkdirSync(fixtureRoot);
  const source = [
    `const { fixtureScope, ownedDirectory } = await import(${JSON.stringify(scopeModule)});`,
    "const directory = ownedDirectory('probe');",
    "fixtureScope.register({ kind: 'probe', id: 'no-ledger', close() {}, remove: () => directory.remove() });",
    "await fixtureScope.close();",
    "console.log('CLOSED');",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], {
    encoding: 'utf8', timeout: 60_000,
    env: { ...process.env, PINVOU_CI_FIXTURE_ROOT: fixtureRoot, PINVOU_CI_RESOURCE_LEDGER: '' },
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /CLOSED/u);
  assert.deepEqual(fs.readdirSync(fixtureRoot), []);
});

test('durable receipts contain the lifecycle state without callbacks or environment data', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-test-'));
  try {
    const scope = new FixtureScope({ ledger: directory });
    const release = scope.register({ kind: 'probe', id: 'owned', close() {} });
    assert.equal(JSON.parse(fs.readFileSync(path.join(directory, 'owned.json'))).state, 'registered');
    await release();
    await release();
    const receipt = JSON.parse(fs.readFileSync(path.join(directory, 'owned.json')));
    assert.equal(receipt.state, 'released');
    assert.deepEqual(Object.keys(receipt).sort(((a, b) => (a < b ? -1 : a > b ? 1 : 0))), ['id', 'kind', 'owner', 'pid', 'schema', 'state']);
  } finally { fs.rmSync(directory, { recursive: true }); }
});

test('a retained owned directory is filed as retained, not released', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-test-'));
  // The deliberately retained payload is test-owned: the assertions must
  // observe it on disk, and this finally retires it afterwards so each run
  // does not leave another directory behind (review P3).
  let payload = null;
  try {
    const scope = new FixtureScope({ ledger: directory });
    // A sentinel read that stays transient keeps the directory on disk by
    // design; the durable receipt must say so instead of claiming released
    // (review P2).
    const owned = ownedDirectory('kept', { readFile: () => { const error = new Error('controlled transient'); error.code = 'EBUSY'; throw error; } });
    payload = owned.path;
    const release = scope.register({ kind: 'probe', id: 'kept', close() {}, remove: owned.remove });
    assert.equal(fs.existsSync(payload), true);
    await release();
    const receipt = JSON.parse(fs.readFileSync(path.join(directory, 'kept.json')));
    assert.equal(receipt.state, 'retained');
    assert.equal(fs.existsSync(payload), true, 'the unverified directory must stay in place');
    // A retained resource is still on disk: its ID and claim must stay reserved.
    assert.throws(() => scope.register({ kind: 'probe', id: 'kept', close() {} }), /duplicate active fixture id/u);
    const secondScope = new FixtureScope({ ledger: directory });
    assert.throws(() => secondScope.register({ kind: 'probe', id: 'kept', close() {} }), /duplicate active fixture id/u);
  } finally {
    if (payload) fs.rmSync(payload, { recursive: true, force: true });
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test('a receipt write failure after a confirmed shutdown does not skip safe removal', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-test-'));
  const payload = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-owned-test-'));
  try {
    const scope = new FixtureScope({ ledger: directory });
    let closed = false;
    let removals = 0;
    const release = scope.register({
      kind: 'probe', id: 'receipt-fail',
      close() { closed = true; },
      remove() { removals += 1; fs.rmSync(payload, { recursive: true, force: true }); },
    });
    // Remove the ledger after registration: the close itself is still
    // confirmable, but neither receipt can be written (review P2). The
    // vanished directory makes every later record() throw ENOENT.
    fs.rmSync(directory, { recursive: true, force: true });
    await assert.rejects(release(), error => error instanceof AggregateError
      && error.message === 'fixture removed but receipt recording failed'
      && error.errors.length === 1
      && error.errors[0].code === 'ENOENT');
    assert.equal(closed, true, 'the close ran and was confirmed');
    assert.equal(fs.existsSync(payload), false, 'the confirmed shutdown still allowed safe removal');
    assert.equal(removals, 1, 'remove ran exactly once despite the receipt failure');
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
    fs.rmSync(payload, { recursive: true, force: true });
  }
});

test('the ambient CI ledger receives receipts from the shared scope', { skip: process.env.PINVOU_CI_RESOURCE_LEDGER ? false : 'PINVOU_CI_RESOURCE_LEDGER is only configured in CI' }, async () => {
  // The CI job asserts its ledger is non-empty after the suite; this leg pins
  // the other half of that contract: when the variable is configured, the
  // shared singleton must actually file durable receipts into it, so a silent
  // recording regression fails CI instead of returning the subsystem to its
  // dormant state. Locally the variable is unset and the leg skips rather
  // than inventing a ledger to write into.
  const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;
  const id = `ambient-${process.pid}`;
  const receipt = path.join(ledger, `${id}.json`);
  const release = fixtureScope.register({ kind: 'probe', id, close() {} });
  try {
    assert.equal(JSON.parse(fs.readFileSync(receipt, 'utf8')).state, 'registered');
  } finally {
    await release();
  }
  assert.equal(JSON.parse(fs.readFileSync(receipt, 'utf8')).state, 'released');
});

test('a vanishing ledger after safe removal reports only the receipt failure without demoting state or re-removing', async t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-vanish-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const payload = ownedDirectory('vanish-payload');
  t.after(() => payload.remove());
  const scope = new FixtureScope({ ledger: directory });
  let removeCalls = 0;
  const release = scope.register({
    kind: 'probe', id: 'vanish', close() {},
    remove() { removeCalls += 1; return payload.remove(); },
  });
  // Fail record() at the atomic rename step (after its JSON payload is written)
  // and observe what state record() attempts to persist after remove().
  const recordedStates = [];
  const realWriteFileSync = fs.writeFileSync;
  const realRenameSync = fs.renameSync;
  let failure;
  try {
    const canonicalReceipt = path.join(fs.realpathSync(directory), 'vanish.json');
    fs.writeFileSync = (target, data, options) => {
      if (String(target).startsWith(`${canonicalReceipt}.`)) recordedStates.push(JSON.parse(data).state);
      return realWriteFileSync(target, data, options);
    };
    fs.renameSync = (from, to) => {
      if (String(to) === canonicalReceipt) {
        const error = new Error('simulated receipt rename failure'); error.code = 'ENOSPC'; throw error;
      }
      return realRenameSync(from, to);
    };
    await release().catch(error => { failure = error; });
  } finally {
    fs.writeFileSync = realWriteFileSync;
    fs.renameSync = realRenameSync;
  }
  assert.ok(failure instanceof AggregateError);
  assert.equal(failure.message, 'fixture removed but receipt recording failed');
  assert.equal(failure.errors.length, 1, 'no duplicate record() failure objects');
  assert.equal(failure.errors[0].code, 'ENOSPC');
  assert.equal(failure.cause, failure.errors[0]);
  assert.deepEqual(recordedStates, ['closed', 'released'], 'removal record() was attempted once with released, never demoted to unconfirmed');
  assert.equal(fs.existsSync(payload.path), false, 'safe removal completed');
  assert.equal(removeCalls, 1);
  // Subsequent release() or scope close() must reuse the memoised teardown and
  // never run remove() again on an already-removed directory.
  await assert.rejects(release(), error => error === failure);
  await assert.rejects(scope.close(), error => error instanceof AggregateError
    && error.errors.includes(failure));
  assert.equal(removeCalls, 1, 'repeated teardown never re-removes the resource');
});

test('a failed remove() still demotes state to unconfirmed and reports removal plus receipt failures', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-remove-fail-'));
  try {
    const scope = new FixtureScope({ ledger: directory });
    const removeError = new Error('controlled remove failure');
    let removeCalls = 0;
    const release = scope.register({
      kind: 'probe', id: 'remove-fail', close() {},
      remove() { removeCalls += 1; throw removeError; },
    });
    fs.rmSync(directory, { recursive: true, force: true });
    await assert.rejects(release(), error => {
      assert.ok(error instanceof AggregateError);
      assert.equal(error.message, 'fixture removal and receipt recording failed');
      assert.equal(error.errors.length, 2);
      assert.equal(error.errors[0], removeError);
      assert.equal(error.errors[1].code, 'ENOENT');
      return true;
    });
    assert.equal(removeCalls, 1);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test('duplicate active fixture ids are refused cleanly without clobbering the live receipt and can be reused after release', async t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-dup-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const otherDirectory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-dup-other-'));
  t.after(() => fs.rmSync(otherDirectory, { recursive: true, force: true }));
  const scope = new FixtureScope({ ledger: directory });
  let firstRemoved = 0;
  const releaseFirst = scope.register({ kind: 'probe', id: 'shared-id', close() {}, remove() { firstRemoved += 1; } });
  const receiptPath = path.join(directory, 'shared-id.json');

  assert.throws(() => scope.register({ kind: 'probe', id: 'shared-id', close() {} }), /duplicate active fixture id: shared-id/u);
  // A second scope pointed at the same ledger must also be refused.
  const secondScope = new FixtureScope({ ledger: directory });
  assert.throws(() => secondScope.register({ kind: 'probe', id: 'shared-id', close() {} }), /duplicate active fixture id/u);
  assert.equal(JSON.parse(fs.readFileSync(receiptPath, 'utf8')).state, 'registered');

  // Unrelated ledgers (and no-ledger scopes) do not share receipt filenames.
  const separateScope = new FixtureScope({ ledger: otherDirectory });
  const releaseSeparate = separateScope.register({ kind: 'probe', id: 'shared-id', close() {} });
  await releaseSeparate();
  await separateScope.close();

  await releaseFirst();
  assert.equal(firstRemoved, 1);
  assert.equal(JSON.parse(fs.readFileSync(receiptPath, 'utf8')).state, 'released');
  await secondScope.close();

  // After release the id may be registered again without touching live state.
  const releaseAgain = scope.register({ kind: 'probe', id: 'shared-id', close() {} });
  assert.equal(JSON.parse(fs.readFileSync(receiptPath, 'utf8')).state, 'registered');
  await releaseAgain();
  assert.equal(firstRemoved, 1);
  await scope.close();
});

test('failed initial registration and unreleased scopes do not wedge or falsely free active ids', async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-rollback-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const ledger = path.join(root, 'ledger');
  const brokenScope = new FixtureScope({ ledger });
  // The constructor canonicalizes (creating missing directories), so remove the
  // ledger after construction to exercise initial receipt persistence failure.
  fs.rmSync(ledger, { recursive: true, force: true });
  assert.throws(() => brokenScope.register({ kind: 'probe', id: 'retry-id', close() {} }), /ENOENT/u);
  fs.mkdirSync(ledger);
  const release = brokenScope.register({ kind: 'probe', id: 'retry-id', close() {} });
  await release();
  await brokenScope.close();

  // An unconfirmed scope keeps its id reserved (its receipt must not be
  // clobbered) and a ledgerless scope still blocks duplicate live ids.
  const noLedger = new FixtureScope();
  noLedger.register({ kind: 'probe', id: 'live-in-memory', close() {} });
  assert.throws(() => noLedger.register({ kind: 'probe', id: 'live-in-memory', close() {} }), /duplicate active fixture id/u);
  await noLedger.close();
  const failing = new FixtureScope({ ledger });
  const releaseFailing = failing.register({ kind: 'probe', id: 'unconfirmed-id', close() { throw new Error('close failed'); } });
  await assert.rejects(releaseFailing(), /close failed/u);
  assert.throws(() => failing.register({ kind: 'probe', id: 'unconfirmed-id', close() {} }), /duplicate active fixture id/u);
});

test('ownedDirectory mkdtemp failures name PINVOU_CI_FIXTURE_ROOT only when it is set', () => {
  const previousRoot = process.env.PINVOU_CI_FIXTURE_ROOT;
  const configuredRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-cfg-root-'));
  const realMkdtemp = fs.mkdtempSync;
  try {
    fs.mkdtempSync = () => { const error = new Error('simulated ENOSPC'); error.code = 'ENOSPC'; throw error; };
    delete process.env.PINVOU_CI_FIXTURE_ROOT;
    assert.throws(() => ownedDirectory('unset-root'), error => {
      assert.ok(error.message.includes(os.tmpdir()), error.message);
      assert.match(error.message, /\(PINVOU_CI_FIXTURE_ROOT is not set\)/u, error.message);
      assert.doesNotMatch(error.message, /^PINVOU_CI_FIXTURE_ROOT could not/u, error.message);
      assert.equal(error.cause?.code, 'ENOSPC');
      return true;
    });

    process.env.PINVOU_CI_FIXTURE_ROOT = configuredRoot;
    assert.throws(() => ownedDirectory('set-root'), error => {
      assert.match(error.message, /^PINVOU_CI_FIXTURE_ROOT could not create a fixture directory under /u, error.message);
      assert.ok(error.message.includes(configuredRoot), error.message);
      assert.doesNotMatch(error.message, /is not set/u);
      assert.equal(error.cause?.code, 'ENOSPC');
      return true;
    });
  } finally {
    fs.mkdtempSync = realMkdtemp;
    if (previousRoot === undefined) delete process.env.PINVOU_CI_FIXTURE_ROOT;
    else process.env.PINVOU_CI_FIXTURE_ROOT = previousRoot;
    fs.rmSync(configuredRoot, { recursive: true, force: true });
  }
});

test('a failed remove persists an unconfirmed terminal receipt while the ledger is intact', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-persist-unconfirmed-'));
  try {
    const scope = new FixtureScope({ ledger: directory });
    const removeError = new Error('controlled persisted remove failure');
    const release = scope.register({
      kind: 'probe', id: 'persist-unconfirmed', close() {},
      remove() { throw removeError; },
    });
    await assert.rejects(release(), error => error === removeError);
    const receipt = JSON.parse(fs.readFileSync(path.join(directory, 'persist-unconfirmed.json'), 'utf8'));
    assert.equal(receipt.schema, 1);
    assert.equal(receipt.state, 'unconfirmed');
    assert.throws(() => scope.register({ kind: 'probe', id: 'persist-unconfirmed', close() {} }), /duplicate active fixture id/u);
    await scope.close().catch(() => {});
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

test('a failed close plus failed receipt write raises AggregateError with both error identities', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ledger-close-dual-fail-'));
  try {
    const scope = new FixtureScope({ ledger: directory });
    const closeError = new Error('controlled close failure for dual fault');
    const receiptError = new Error('simulated receipt write failure');
    receiptError.code = 'ENOSPC';
    let failReceipt = false;
    const release = scope.register({
      kind: 'probe', id: 'close-dual-fail',
      close() { failReceipt = true; throw closeError; },
    });
    const target = path.join(fs.realpathSync(directory), 'close-dual-fail.json');
    const realRenameSync = fs.renameSync;
    try {
      fs.renameSync = (from, to) => {
        if (failReceipt && String(to) === target) throw receiptError;
        return realRenameSync(from, to);
      };
      await assert.rejects(release(), error => {
        assert.ok(error instanceof AggregateError);
        assert.equal(error.message, 'fixture close and receipt recording failed');
        assert.deepEqual(error.errors, [closeError, receiptError]);
        assert.equal(error.errors[0], closeError);
        assert.equal(error.errors[1], receiptError);
        assert.equal(error.cause, receiptError);
        return true;
      });
    } finally {
      fs.renameSync = realRenameSync;
    }
    // The unconfirmed receipt could not be persisted, and the failed ID stays reserved.
    assert.equal(JSON.parse(fs.readFileSync(path.join(directory, 'close-dual-fail.json'), 'utf8')).state, 'registered');
    assert.throws(() => scope.register({ kind: 'probe', id: 'close-dual-fail', close() {} }), /duplicate active fixture id/u);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});
