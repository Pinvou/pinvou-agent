import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { FixtureScope, ownedDirectory } from './helpers/fixture-scope.mjs';

const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
const sleep = ms => new Promise(resolve => { setTimeout(resolve, ms); });

function makeRoot(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-965-ids-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  return root;
}

function cleanEnv(overrides = {}) {
  const env = { ...process.env, ...overrides };
  delete env.NODE_TEST_CONTEXT;
  return env;
}

async function startHolder(t, { ledger, id }) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-965-holder-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const readyFile = path.join(directory, 'ready');
  const doneFile = path.join(directory, 'done');
  const source = [
    "import fs from 'node:fs';",
    `const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    `const release = fixtureScope.register({ kind: 'probe', id: ${JSON.stringify(id)}, close() {}, remove() {} });`,
    `fs.writeFileSync(${JSON.stringify(readyFile)}, String(process.pid));`,
    'const timer = setInterval(() => {',
    `  if (fs.existsSync(${JSON.stringify(doneFile)})) {`,
    '    clearInterval(timer);',
    '    release().then(() => process.exit(0), error => { console.error(error); process.exit(1); });',
    '  }',
    '}, 20);',
  ].join('\n');
  const child = spawn(process.execPath, ['--input-type=module', '--eval', source], {
    env: cleanEnv({ PINVOU_CI_RESOURCE_LEDGER: ledger }),
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let stderr = '';
  child.stderr.on('data', chunk => { stderr += chunk; });
  const exited = once(child, 'close');
  t.after(() => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
  });
  for (let waited = 0; waited < 10_000 && !fs.existsSync(readyFile); waited += 20) {
    if (child.exitCode !== null) throw new Error(`holder exited early (${child.exitCode}): ${stderr}`);
    await sleep(20);
  }
  assert.ok(fs.existsSync(readyFile), `holder did not become ready: ${stderr}`);
  return {
    child,
    pid: child.pid,
    async finish() {
      fs.writeFileSync(doneFile, 'done');
      const [code, signal] = await exited;
      assert.equal(code, 0, `holder failed to release cleanly (${code}, ${signal}): ${stderr}`);
    },
  };
}

function runContender({ ledger, id, chdirTo }) {
  const source = [
    chdirTo ? `process.chdir(${JSON.stringify(chdirTo)});` : '',
    "try {",
    `  const { fixtureScope } = await import(${JSON.stringify(scopeModule)});`,
    `  fixtureScope.register({ kind: 'probe', id: ${JSON.stringify(id)}, close() {}, remove() {} });`,
    "  await fixtureScope.close();",
    "} catch (error) {",
    "  console.error(error?.message || String(error));",
    "  process.exit(2);",
    "}",
  ].join('\n');
  return spawnSync(process.execPath, ['--input-type=module', '--eval', source], {
    env: cleanEnv({ PINVOU_CI_RESOURCE_LEDGER: ledger }),
    encoding: 'utf8',
    timeout: 20_000,
  });
}

test('two real processes sharing a ledger cannot double-register a live explicit id and release frees reuse', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const id = 'shared-receipt-id';

  const holder = await startHolder(t, { ledger, id });
  const receiptPath = path.join(ledger, `${id}.json`);
  try {
    const initial = JSON.parse(fs.readFileSync(receiptPath, 'utf8'));
    assert.equal(initial.state, 'registered');
    assert.equal(initial.pid, holder.pid);

    const contender = runContender({ ledger, id });
    assert.notEqual(contender.status, 0, `contender must fail while holder is live: ${contender.stdout}\n${contender.stderr}`);
    assert.match(contender.stderr, /duplicate active fixture id/u);
    assert.ok(typeof initial.owner === 'string' && initial.owner.length > 0, 'receipt carries an owner token');

    const afterContender = JSON.parse(fs.readFileSync(receiptPath, 'utf8'));
    assert.deepEqual(afterContender, initial, 'failed contender left the live receipt and owner untouched');
  } finally {
    await holder.finish();
  }

  const released = JSON.parse(fs.readFileSync(receiptPath, 'utf8'));
  assert.equal(released.state, 'released');
  assert.equal(released.pid, holder.pid);
  assert.equal(released.schema, 1);

  // The released ID can be claimed again by a new process without stale claim blockage.
  const reuse = runContender({ ledger, id });
  assert.equal(reuse.status, 0, reuse.stdout + reuse.stderr);
  const reused = JSON.parse(fs.readFileSync(receiptPath, 'utf8'));
  assert.equal(reused.state, 'released');
  assert.notEqual(reused.owner, released.owner, 'reused ID receipt carries the new owner token');
  assert.deepEqual(fs.readdirSync(ledger).sort((a, b) => a.localeCompare(b)), [`${id}.json`], 'only the receipt JSON remains in the ledger root');
});

test('a symlink alias to the ledger and case-only id variants cannot bypass cross-process claims', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const alias = path.join(root, 'ledger-alias');
  fs.symlinkSync(ledger, alias, process.platform === 'win32' ? 'junction' : 'dir');
  const unrelatedCwd = path.join(root, 'unrelated-cwd');
  fs.mkdirSync(unrelatedCwd);

  const holder = await startHolder(t, { ledger, id: 'CaseId' });
  try {
    const initial = JSON.parse(fs.readFileSync(path.join(ledger, 'CaseId.json'), 'utf8'));
    const viaAlias = runContender({ ledger: alias, id: 'CaseId', chdirTo: unrelatedCwd });
    assert.notEqual(viaAlias.status, 0, 'symlink alias to the same ledger must not allow a duplicate claim');
    assert.match(viaAlias.stderr, /duplicate active fixture id/u);

    const viaCase = runContender({ ledger: alias, id: 'caseid' });
    assert.notEqual(viaCase.status, 0, 'case-only id variant must collide on the case-normalized claim hash');
    assert.match(viaCase.stderr, /duplicate active fixture id/u);

    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(ledger, 'CaseId.json'), 'utf8')), initial);
    assert.deepEqual(fs.readdirSync(unrelatedCwd), []);
  } finally {
    await holder.finish();
  }
  assert.equal(JSON.parse(fs.readFileSync(path.join(ledger, 'CaseId.json'), 'utf8')).state, 'released');
});

test('in-process duplicate keys are canonical across symlink ledgers and case-only ids', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const alias = path.join(root, 'alias');
  fs.symlinkSync(ledger, alias, process.platform === 'win32' ? 'junction' : 'dir');

  const first = new FixtureScope({ ledger: alias });
  assert.equal(first.ledger, fs.realpathSync(ledger));
  const release = first.register({ kind: 'probe', id: 'CaseOnly', close() {} });

  const second = new FixtureScope({ ledger });
  assert.throws(() => second.register({ kind: 'probe', id: 'caseonly', close() {} }), /duplicate active fixture id/u);
  await release();
});

test('ledger paths must be absolute and canonicalized so chdir never splits receipts', async t => {
  for (const bad of ['rel-ledger', '.']) {
    assert.throws(() => new FixtureScope({ ledger: bad }), /PINVOU_CI_RESOURCE_LEDGER|absolute/u);
    const result = spawnSync(process.execPath, ['--input-type=module', '--eval', `await import(${JSON.stringify(scopeModule)});`], {
      env: cleanEnv({ PINVOU_CI_RESOURCE_LEDGER: bad }),
      encoding: 'utf8',
    });
    assert.notEqual(result.status, 0, `PINVOU_CI_RESOURCE_LEDGER=${bad} must fail import`);
    assert.match(result.stderr, /PINVOU_CI_RESOURCE_LEDGER/u);
  }

  const root = makeRoot(t);
  const realParent = path.join(root, 'real-parent');
  fs.mkdirSync(realParent);
  const ledger = path.join(realParent, 'ledger');
  fs.mkdirSync(ledger);
  const linkedParent = path.join(root, 'linked-parent');
  fs.symlinkSync(realParent, linkedParent, process.platform === 'win32' ? 'junction' : 'dir');

  const otherCwd = path.join(root, 'other-cwd');
  fs.mkdirSync(otherCwd);
  const scope = new FixtureScope({ ledger: path.join(linkedParent, 'ledger') });
  assert.equal(scope.ledger, fs.realpathSync(ledger));
  const release = scope.register({ kind: 'probe', id: 'chdir-safe', close() {} });
  const previousCwd = process.cwd();
  try {
    process.chdir(otherCwd);
    await release();
  } finally {
    process.chdir(previousCwd);
  }
  assert.deepEqual(fs.readdirSync(otherCwd), []);
  assert.equal(JSON.parse(fs.readFileSync(path.join(ledger, 'chdir-safe.json'), 'utf8')).state, 'released');
});

test('receipt writes never overwrite an unreleased receipt owned by a different registration token', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const foreignPath = path.join(ledger, 'foreign.json');
  const foreignReceipt = { schema: 1, kind: 'probe', id: 'foreign', state: 'registered', pid: 999999, owner: 'other-owner' };
  fs.writeFileSync(foreignPath, JSON.stringify(foreignReceipt));

  const scope = new FixtureScope({ ledger });
  assert.throws(() => scope.register({ kind: 'probe', id: 'foreign', close() {} }), /owner mismatch|duplicate/u);
  assert.deepEqual(JSON.parse(fs.readFileSync(foreignPath, 'utf8')), foreignReceipt);

  // The failed attempt must roll back its claim so the name is usable once the foreign receipt is retired.
  fs.rmSync(foreignPath);
  const release = scope.register({ kind: 'probe', id: 'foreign', close() {} });
  await release();
  assert.equal(JSON.parse(fs.readFileSync(foreignPath, 'utf8')).state, 'released');
});

test('Windows DOS device names and path-like ids are rejected at registration', () => {
  const scope = new FixtureScope();
  const invalidIds = ['CON', 'con', 'PRN', 'AUX', 'NUL', 'COM1', 'COM9', 'com5', 'LPT1', 'LPT9', 'lpt3', 'foo/bar', 'foo\\bar', '..', '.dot', 'dot.', 'dot '];
  for (const id of invalidIds) {
    assert.throws(() => scope.register({ kind: 'probe', id, close() {} }), /invalid fixture resource registration/u, id);
  }
});

test('ownedDirectory rejects traversal labels, wraps lstat errors with the variable name, and stays under base', t => {
  const root = makeRoot(t);
  const previous = process.env.PINVOU_CI_FIXTURE_ROOT;
  try {
    process.env.PINVOU_CI_FIXTURE_ROOT = root;
    for (const label of ['x/../../escape', '../escape', '.hidden', '-lead', '', 'bad label', 'x/y', 'x\\y', 'a'.repeat(42)]) {
      assert.throws(() => ownedDirectory(label), /label/u, label);
    }
    assert.deepEqual(fs.readdirSync(root), [], 'rejected labels created no fixture directories');

    const valid = ownedDirectory('Safe-Label1');
    assert.equal(path.dirname(fs.realpathSync(valid.path)), fs.realpathSync(root));
    valid.remove();

    const plainFile = path.join(root, 'plain-file');
    fs.writeFileSync(plainFile, 'x');
    process.env.PINVOU_CI_FIXTURE_ROOT = path.join(plainFile, 'child');
    assert.throws(() => ownedDirectory('safe'), /PINVOU_CI_FIXTURE_ROOT/u);

    const realLstatSync = fs.lstatSync;
    process.env.PINVOU_CI_FIXTURE_ROOT = root;
    try {
      fs.lstatSync = (target, options) => {
        if (String(target) === root) { const error = new Error('simulated EACCES'); error.code = 'EACCES'; throw error; }
        return realLstatSync(target, options);
      };
      assert.throws(() => ownedDirectory('safe'), /PINVOU_CI_FIXTURE_ROOT/u);
    } finally {
      fs.lstatSync = realLstatSync;
    }
  } finally {
    if (previous === undefined) delete process.env.PINVOU_CI_FIXTURE_ROOT;
    else process.env.PINVOU_CI_FIXTURE_ROOT = previous;
  }
});

// Round-6 review P2: one worker's releaseId() can remove the empty per-ledger
// claims directory between another worker's mkdirSync and lstatSync. The
// bounded ENOENT retry used to cover only openSync, so that interleaving
// failed the whole registration. The tests below reproduce the interleaving
// deterministically and pin that the other claim-directory guards survive.
function claimsDirectoryFor(ledger) {
  const canonical = fs.realpathSync(ledger);
  return path.join(os.tmpdir(), 'pinvou-fixture-claims', createHash('sha256').update(canonical).digest('hex'));
}

function enoent(syscall, target) {
  const error = new Error(`${syscall}: no such file or directory, ${syscall} '${target}'`);
  error.code = 'ENOENT';
  error.errno = -2;
  error.syscall = syscall;
  error.path = target;
  return error;
}

test('a concurrent last-claim release between mkdirSync and the directory check retries instead of failing registration', t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const scope = new FixtureScope({ ledger });
  const claimsDirectory = claimsDirectoryFor(ledger);

  const realLstatSync = fs.lstatSync;
  let injected = 0;
  try {
    fs.lstatSync = (target, options) => {
      if (injected === 0 && target === claimsDirectory) {
        // Simulate the other worker's rmdirSync landing exactly here.
        injected += 1;
        throw enoent('lstat', target);
      }
      return realLstatSync(target, options);
    };
    const release = scope.register({ kind: 'probe', id: 'race-winner', close() {}, remove() {} });
    assert.equal(injected, 1, 'the controlled interleaving must have been exercised exactly once');
    fs.lstatSync = realLstatSync;
    return release().then(() => {
      const receipt = JSON.parse(fs.readFileSync(path.join(ledger, 'race-winner.json'), 'utf8'));
      assert.equal(receipt.state, 'released',
        'the registration must survive the interleaving and release cleanly');
    });
  } finally {
    fs.lstatSync = realLstatSync;
  }
});

test('persistent claim-directory disappearance still fails after the bounded retries', t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const scope = new FixtureScope({ ledger });
  const claimsDirectory = claimsDirectoryFor(ledger);

  const realLstatSync = fs.lstatSync;
  let injected = 0;
  try {
    fs.lstatSync = (target, options) => {
      if (target === claimsDirectory) {
        injected += 1;
        throw enoent('lstat', target);
      }
      return realLstatSync(target, options);
    };
    assert.throws(() => scope.register({ kind: 'probe', id: 'race-loser', close() {} }),
      error => error?.code === 'ENOENT',
      'an unresolvable claim directory must surface its ENOENT, not a masked success');
    assert.ok(injected >= 2 && injected <= 4, `the directory check must stay inside the bounded retry loop (saw ${injected} attempts)`);
  } finally {
    fs.lstatSync = realLstatSync;
  }
});

test('a symbolic-link claim directory is still rejected while the retry covers ENOENT', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const scope = new FixtureScope({ ledger });
  const claimsDirectory = claimsDirectoryFor(ledger);
  const outside = path.join(root, 'outside-claims');
  fs.mkdirSync(outside);
  fs.mkdirSync(path.dirname(claimsDirectory), { recursive: true });
  fs.symlinkSync(outside, claimsDirectory, process.platform === 'win32' ? 'junction' : 'dir');
  // The shared pinvou-fixture-claims root also carries other workers' live
  // reservations (one hashed subdirectory per ledger). Teardown may remove
  // only this test's own link; recursively deleting the root would drop
  // sibling claims (round-16 review P2).
  const siblingLedger = path.join(root, 'sibling-ledger');
  fs.mkdirSync(siblingLedger);
  const siblingScope = new FixtureScope({ ledger: siblingLedger });
  const siblingRelease = siblingScope.register({ kind: 'probe', id: 'sibling-claim', close() {}, remove() {} });
  const siblingClaimDirectory = claimsDirectoryFor(siblingLedger);
  const siblingClaimFile = path.join(siblingClaimDirectory,
    fs.readdirSync(siblingClaimDirectory).find(name => name.endsWith('.claim')));
  t.after(() => {
    fs.rmSync(claimsDirectory, { force: true });
    siblingRelease();
  });

  try {
    assert.throws(() => scope.register({ kind: 'probe', id: 'symlinked-claims', close() {} }),
      /fixture claim directory is not a plain directory/u,
      'the identity guard must keep rejecting non-plain claim directories');
    assert.equal(fs.readdirSync(outside).length, 0, 'no claim file escaped into the symlink target');
  } finally {
    fs.rmSync(claimsDirectory, { force: true });
  }

  // After this test retired only its own link, a sibling ledger's live claim
  // must be untouched and releasable.
  assert.ok(fs.existsSync(siblingClaimFile), 'a sibling ledger live claim must survive this test teardown');
  await siblingRelease();
  assert.equal(JSON.parse(fs.readFileSync(path.join(siblingLedger, 'sibling-claim.json'), 'utf8')).state, 'released',
    'the sibling claim stays reserved until its own owner releases it');
});
