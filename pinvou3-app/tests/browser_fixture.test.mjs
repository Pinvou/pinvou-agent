import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { launchBrowser } from './helpers/browser-fixture.mjs';
import { FixtureScope } from './helpers/fixture-scope.mjs';

function fixture() {
  const scope = new FixtureScope();
  let removals = 0;
  // No real browser or profile is created: exercise the actual lease decisions.
  const createDirectory = () => ({ path: 'controlled-profile', remove() { removals++; } });
  return { scope, createDirectory, removals: () => removals };
}

for (const failure of ['launch-rejected', 'missing-handle', 'handle-read-rejected']) {
  test(`browser ${failure} preserves the failure and retires the never-started profile`, async () => {
    // Retention exists for an unconfirmed LIVE resource. A launch that never
    // returned a child handle owns nothing to confirm, so its private profile
    // must be retired instead of leaking a pinvou-chrome-* directory forever.
    const lease = fixture();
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
    await lease.scope.close();
    assert.equal(lease.removals(), 1);
  });
}

test('browser with an exited child retires after acknowledged close and only once', async () => {
  const lease = fixture();
  const child = Object.assign(new EventEmitter(), { exitCode: 0, signalCode: null });
  const browser = { connected: true, process: () => child,
    async close() { assert.equal(lease.removals(), 0); this.connected = false; child.emit('close'); } };
  assert.equal(await launchBrowser(async () => browser, {}, lease), browser);
  await browser.close();
  await browser.close();
  await lease.scope.close();
  assert.equal(lease.removals(), 1);
});

for (const exitCode of [null, 0]) {
  test(`native close without child close acknowledgement retains the profile (exitCode=${exitCode})`, async () => {
    const lease = fixture();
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
    child.emit('close');
    await closing;
    assert.equal(lease.removals(), 1);
  });
}

test('an exited child without an observed close remains unconfirmed', async () => {
  const lease = fixture();
  const child = Object.assign(new EventEmitter(), { exitCode: 0, signalCode: null });
  const browser = { connected: true, process: () => child,
    async close() { this.connected = false; } };
  await launchBrowser(async () => browser, {}, lease);
  await assert.rejects(browser.close(), /owned browser wrapper close was not confirmed/);
  assert.equal(lease.removals(), 0);
  child.emit('close');
  await assert.rejects(lease.scope.close(), /did not become clean/);
  assert.equal(lease.removals(), 0);
});

test('registration failure removes the unused private profile without launching', async () => {
  const lease = fixture();
  await lease.scope.close();
  let launched = false;
  await assert.rejects(launchBrowser(async () => { launched = true; }, {}, lease), /already closing/);
  assert.equal(launched, false);
  assert.equal(lease.removals(), 1);
});
