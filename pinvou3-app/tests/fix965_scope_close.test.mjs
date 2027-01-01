import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { FixtureScope } from './helpers/fixture-scope.mjs';

function makeRoot(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-965-close-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  return root;
}

test('a failing sibling close still retires and releases healthy resources without terminal closed receipts', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const healthyDir = path.join(root, 'healthy-profile');
  fs.mkdirSync(healthyDir);
  fs.writeFileSync(path.join(healthyDir, 'marker'), 'data');

  const scope = new FixtureScope({ ledger });
  const badCloseError = new Error('controlled bad-b close failure');
  let healthyRemoves = 0;
  let badRemoves = 0;

  scope.register({
    kind: 'probe', id: 'healthy-a',
    close() {},
    remove() { healthyRemoves += 1; fs.rmSync(healthyDir, { recursive: true, force: true }); },
  });
  scope.register({
    kind: 'probe', id: 'bad-b',
    close() { throw badCloseError; },
    remove() { badRemoves += 1; },
  });

  await assert.rejects(scope.close(), error => error instanceof AggregateError && error.errors.includes(badCloseError));
  await assert.rejects(scope.close(), error => error instanceof AggregateError);

  assert.equal(healthyRemoves, 1, 'healthy-a remove ran exactly once');
  assert.equal(badRemoves, 0, 'an unconfirmed close never authorizes deleting the live resource');
  assert.equal(fs.existsSync(healthyDir), false, 'healthy-a directory was retired');

  const healthyReceipt = JSON.parse(fs.readFileSync(path.join(ledger, 'healthy-a.json'), 'utf8'));
  assert.equal(healthyReceipt.schema, 1);
  assert.equal(healthyReceipt.state, 'released');
  const badReceipt = JSON.parse(fs.readFileSync(path.join(ledger, 'bad-b.json'), 'utf8'));
  assert.equal(badReceipt.state, 'unconfirmed');
  for (const name of fs.readdirSync(ledger).filter(entry => entry.endsWith('.json'))) {
    const receipt = JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8'));
    assert.notEqual(receipt.state, 'closed');
  }

  // healthy-a's reservation and cross-process claim were released; bad-b's stay reserved.
  const nextScope = new FixtureScope({ ledger });
  assert.throws(() => nextScope.register({ kind: 'probe', id: 'bad-b', close() {} }), /duplicate active fixture id/u);
  const reRelease = nextScope.register({ kind: 'probe', id: 'healthy-a', close() {} });
  await reRelease();
  assert.equal(JSON.parse(fs.readFileSync(path.join(ledger, 'healthy-a.json'), 'utf8')).state, 'released');
});

test('a failing remove after a confirmed close also leaves a terminal unconfirmed receipt while siblings release', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const scope = new FixtureScope({ ledger });
  const removeError = new Error('controlled remove failure');

  scope.register({ kind: 'probe', id: 'clean-one', close() {}, remove() {} });
  scope.register({ kind: 'probe', id: 'remove-bad', close() {}, remove() { throw removeError; } });

  await assert.rejects(scope.close(), error => error instanceof AggregateError
    && error.errors.includes(removeError));
  assert.equal(JSON.parse(fs.readFileSync(path.join(ledger, 'clean-one.json'), 'utf8')).state, 'released');
  assert.equal(JSON.parse(fs.readFileSync(path.join(ledger, 'remove-bad.json'), 'utf8')).state, 'unconfirmed');
});

test('receipt temp files are removed when renameSync fails and failed initial registration rolls back cleanly', async t => {
  const root = makeRoot(t);
  const ledger = path.join(root, 'ledger');
  fs.mkdirSync(ledger);
  const scope = new FixtureScope({ ledger });
  const renameError = new Error('simulated ENOSPC on rename');
  renameError.code = 'ENOSPC';

  const realRenameSync = fs.renameSync;
  let failRename = true;
  try {
    fs.renameSync = (from, to) => {
      if (failRename && path.basename(String(to)) === 'fresh-fail.json') throw renameError;
      return realRenameSync(from, to);
    };
    assert.throws(() => scope.register({ kind: 'probe', id: 'fresh-fail', close() {} }), error => error === renameError);
  } finally {
    fs.renameSync = realRenameSync;
  }
  assert.deepEqual(fs.readdirSync(ledger), [], 'failed initial registration left no receipt or orphan .tmp files');

  const release = scope.register({ kind: 'probe', id: 'fresh-fail', close() {} });
  failRename = true;
  try {
    fs.renameSync = (from, to) => {
      if (failRename && path.basename(String(to)) === 'fresh-fail.json') throw renameError;
      return realRenameSync(from, to);
    };
    await assert.rejects(release(), error => error instanceof AggregateError
      && error.errors.includes(renameError));
  } finally {
    fs.renameSync = realRenameSync;
    failRename = false;
  }
  assert.deepEqual(fs.readdirSync(ledger), ['fresh-fail.json'], 'no orphan .tmp file survived failed removal receipt rename');

  // record() never persisted released: the ID stays reserved and its claim is not dropped.
  const otherScope = new FixtureScope({ ledger });
  assert.throws(() => otherScope.register({ kind: 'probe', id: 'fresh-fail', close() {} }), /duplicate active fixture id/u);
});
