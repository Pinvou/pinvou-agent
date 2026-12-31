import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { createHash } from 'node:crypto';
import { launchBrowser } from './helpers/browser-fixture.mjs';
import { FixtureScope, ownedDirectory } from './helpers/fixture-scope.mjs';

// Claims live outside the ledger root, keyed by the canonical ledger path
// (helpers/fixture-scope.mjs); negative cases that keep an unconfirmed claim
// reserved must retire their own claim file after the assertions.
function claimsDirectoryFor(ledgerPath) {
  return path.join(os.tmpdir(), 'pinvou-fixture-claims', createHash('sha256').update(fs.realpathSync(ledgerPath)).digest('hex'));
}

function fixture(t) {
  const ledger = ownedDirectory('browser-lease-test');
  t.after(() => ledger.remove());
  const scope = new FixtureScope({ ledger: ledger.path });
  let removals = 0;
  // No real browser or profile is created: exercise the actual lease decisions.
  const createDirectory = () => ({ path: 'controlled-profile', remove() { removals++; } });
  // Only receipt files: an owned ledger directory also carries the
  // creation-time identity sentinel from helpers/fixture-scope.mjs.
  const receipts = () => fs.readdirSync(ledger.path)
    .filter(name => name.endsWith('.json'))
    .map(name => JSON.parse(fs.readFileSync(path.join(ledger.path, name), 'utf8')));
  return { scope, createDirectory, receipts, removals: () => removals };
}

for (const failure of ['launch-rejected', 'missing-handle', 'handle-read-rejected']) {
  test(`browser ${failure} preserves the failure and retires the never-started profile`, async t => {
    // Retention exists for an unconfirmed LIVE resource. A launch that never
    // returned a child handle owns nothing to confirm, so its private profile
    // must be retired instead of leaking a pinvou-chrome-* directory forever.
    const lease = fixture(t);
    const primary = new Error('controlled launch or handle failure');
    let launchCalls = 0;
    const launch = async options => {
      launchCalls++;
      assert.equal(options.userDataDir, 'controlled-profile');
      if (failure === 'launch-rejected') throw primary;
      return { connected: false, close() {}, process() {
        if (failure === 'handle-read-rejected') throw primary;
        return null;
      } };
    };
    await assert.rejects(launchBrowser(launch, {}, lease), error => failure === 'missing-handle'
      ? /process handle is unavailable/.test(error.message) : error === primary);
    assert.equal(launchCalls, 1);
    assert.equal(lease.removals(), 1);
    assert.deepEqual(lease.receipts().map(({ state }) => state), ['released']);
    await lease.scope.close();
    assert.equal(lease.removals(), 1);
    assert.deepEqual(lease.receipts().map(({ state }) => state), ['released']);
  });
}

test('browser with an exited child retires after acknowledged close and only once', async t => {
  const lease = fixture(t);
  const child = Object.assign(new EventEmitter(), { exitCode: 0, signalCode: null });
  const browser = { connected: true, process: () => child,
    async close() { assert.equal(lease.removals(), 0); this.connected = false; child.emit('close'); } };
  assert.equal(await launchBrowser(async () => browser, {}, lease), browser);
  await browser.close();
  await browser.close();
  await lease.scope.close();
  assert.equal(lease.removals(), 1);
  assert.deepEqual(lease.receipts().map(({ state }) => state), ['released']);
});

for (const exitCode of [null, 0]) {
  test(`native close without child close acknowledgement retains the profile (exitCode=${exitCode})`, async t => {
    const lease = fixture(t);
    const child = Object.assign(new EventEmitter(), { exitCode, signalCode: null });
    let acknowledgeRequest;
    const requested = new Promise(resolve => { acknowledgeRequest = resolve; });
    const browser = { connected: true, process: () => child,
      async close() { this.connected = false; acknowledgeRequest(); } };
    await launchBrowser(async () => browser, {}, lease);
    let closed = false;
    const closing = browser.close().then(() => { closed = true; });
    await requested;
    // Let all already-ready promise continuations settle, without delivering
    // the child acknowledgement. exit alone must not complete the lease.
    await new Promise(resolve => { setImmediate(resolve); });
    assert.equal(closed, false);
    assert.equal(lease.removals(), 0);
    assert.deepEqual(lease.receipts().map(({ state }) => state), ['registered']);
    child.emit('close');
    await closing;
    assert.equal(lease.removals(), 1);
    assert.deepEqual(lease.receipts().map(({ state }) => state), ['released']);
  });
}

test('an exited child without an observed close remains unconfirmed', async t => {
  const lease = fixture(t);
  const child = Object.assign(new EventEmitter(), { exitCode: 0, signalCode: null });
  const browser = { connected: true, process: () => child,
    async close() { this.connected = false; } };
  await launchBrowser(async () => browser, {}, lease);
  // The unconfirmed close keeps its ID claim reserved by design; retire this
  // test's own claim file after the assertions so the shared claims root
  // stays clean (round-16 review P3).
  const claimsDirectory = claimsDirectoryFor(lease.scope.ledger);
  t.after(() => {
    let entries;
    try { entries = fs.readdirSync(claimsDirectory); } catch { return; }
    for (const entry of entries) {
      if (entry.endsWith('.claim')) fs.rmSync(path.join(claimsDirectory, entry), { force: true });
    }
    try { fs.rmdirSync(claimsDirectory); } catch { /* a sibling claim may still be live */ }
  });
  await assert.rejects(browser.close(), /owned browser wrapper close was not confirmed/);
  assert.equal(lease.removals(), 0);
  assert.deepEqual(lease.receipts().map(({ state }) => state), ['unconfirmed']);
  child.emit('close');
  await assert.rejects(lease.scope.close(), /did not become clean/);
  assert.equal(lease.removals(), 0);
  assert.deepEqual(lease.receipts().map(({ state }) => state), ['unconfirmed']);
});

test('teardown racing a pending launch waits for the late handle and stops it before reporting release', async t => {
  const lease = fixture(t);
  const child = Object.assign(new EventEmitter(), { exitCode: null, signalCode: null });
  let closeCalls = 0;
  const browser = { connected: true, process: () => child,
    async close() { this.connected = false; child.emit('close'); closeCalls++; } };
  let releaseLaunch;
  const launchGate = new Promise(resolve => { releaseLaunch = resolve; });
  const launched = launchBrowser(async () => { await launchGate; return browser; }, {}, lease);
  t.after(() => { releaseLaunch?.(); });
  // Teardown starts while the launch is still parked on the barrier.
  const closing = lease.scope.close();
  let settled = false;
  closing.then(() => { settled = true; }, () => { settled = true; });
  // Drain every already-scheduled continuation: a correct close is still
  // waiting for the launch settlement instead of finishing over it.
  await new Promise(resolve => { setImmediate(resolve); });
  assert.equal(settled, false, 'scope close must not release a browser whose launch is still pending');
  releaseLaunch();
  assert.equal(await launched, browser, 'the caller still receives the late-resolved browser');
  await closing;
  assert.equal(closeCalls, 1, 'the late handle must be stopped exactly once before release is reported');
  assert.equal(lease.removals(), 1);
  assert.deepEqual(lease.receipts().map(({ state }) => state), ['released']);
});

test('registration failure removes the unused private profile without launching', async t => {
  const lease = fixture(t);
  await lease.scope.close();
  let launched = false;
  await assert.rejects(launchBrowser(async () => { launched = true; }, {}, lease), /already closing/);
  assert.equal(launched, false);
  assert.equal(lease.removals(), 1);
  assert.deepEqual(lease.receipts(), []);
});
