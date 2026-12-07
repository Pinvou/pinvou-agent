import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnNdjsonChild, stopNdjsonChild } from './helpers/ndjson-child-driver.mjs';
import { confirmedChildStopper } from './helpers/browser-wrapper-fixture-cleanup.mjs';

const childSource = `
  import { createInterface } from 'node:readline';
  createInterface({ input: process.stdin }).on('line', line => {
    const message = JSON.parse(line);
    if (message.method === 'hold') return;
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: message.id, result: message.params }) + '\\n');
  });
`;

for (const [name, options, expectedLabel] of [
  ['numeric', 25, 'hold'],
  ['labelled options', { timeoutMs: 25, label: 'bounded read' }, 'bounded read'],
]) {
  test(`NDJSON driver retains ${name} deadlines and remains reusable`, { timeout: 10_000 }, async t => {
    const driver = spawnNdjsonChild({
      args: ['--input-type=module', '-e', childSource],
      timeoutMs: 60_000,
      unrefTimeout: true,
    });
    t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
    assert.deepEqual((await driver.request('ready', { ready: true })).result, { ready: true });
    await assert.rejects(driver.request('hold', { privateFixtureValue: 'not-a-diagnostic-field' }, options), error => {
      assert.match(error.message, new RegExp(`^${expectedLabel} timed out after 25ms \\(request \\d+\\); observer:`));
      const observed = error.childDiagnostic;
      assert.equal(observed.pid, driver.child.pid);
      assert.equal(observed.deadlineMs, 25);
      assert.ok(observed.observedMs > 0);
      assert.equal(observed.spawned, true);
      assert.equal(observed.exited, false);
      assert.equal(observed.closed, false);
      assert.ok(observed.stdoutBytes > 0);
      assert.equal(observed.stderrBytes, 0);
      assert.equal(observed.pendingRequests, 0);
      assert.equal(typeof observed.observerProcessCpuMs, 'number');
      assert.equal(typeof observed.timerDelayMs, 'number');
      assert.doesNotMatch(JSON.stringify(observed), /privateFixtureValue|not-a-diagnostic-field/u);
      assert.match(error.message, /; observation: /u);
      const diagnostic = JSON.parse(error.message.match(/; observer: (\{[^\n]+?\}); child stderr:/)[1]);
      assert.deepEqual(Object.keys(diagnostic).sort(((a, b) => (a < b ? -1 : a > b ? 1 : 0))),
        ['child_exit_code', 'observer_elapsed_ms', 'observer_loop_max_delay_ms']);
      assert.ok(Number.isSafeInteger(diagnostic.observer_elapsed_ms) && diagnostic.observer_elapsed_ms >= 0);
      assert.ok(Number.isSafeInteger(diagnostic.observer_loop_max_delay_ms) && diagnostic.observer_loop_max_delay_ms >= 0);
      assert.equal(diagnostic.child_exit_code, null);
      return true;
    });
    assert.deepEqual((await driver.request('echo', { afterTimeout: true })).result, { afterTimeout: true });
  });
}

const malformedSource = `
  import { createInterface } from 'node:readline';
  createInterface({ input: process.stdin }).on('line', line => {
    const message = JSON.parse(line);
    if (message.method === 'garbage') { process.stdout.write('NOT JSON AT ALL\\n'); return; }
    if (message.method === 'hold') return;
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: message.id, result: message.params }) + '\\n');
  });
`;

test('a malformed stdout line rejects every pending request and keeps the driver usable', { timeout: 10_000 }, async t => {
  const driver = spawnNdjsonChild({ args: ['--input-type=module', '-e', malformedSource], timeoutMs: 60_000 });
  t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
  // Attach the handlers before the child answers so no rejection is unhandled.
  const pending = [
    driver.request('hold', { privateFixtureValue: 'not-a-diagnostic-field' }),
    driver.request('hold', {}),
  ].map(request => request.then(() => null, error => error));
  driver.notify('garbage');
  for (const error of await Promise.all(pending)) {
    assert.match(error.message, /^ndjson child wrote a non-JSON line: /u);
    assert.match(error.message, /; line: NOT JSON AT ALL$/u);
  }
  assert.equal(driver.child.exitCode, null);
  assert.equal(driver.diagnostic().malformedLines, 1);
  assert.equal(driver.diagnostic().pendingRequests, 0);
  assert.deepEqual((await driver.request('echo', { afterMalformed: true })).result, { afterMalformed: true });
});

const splitWriteSource = `
  import { createInterface } from 'node:readline';
  createInterface({ input: process.stdin }).on('line', async line => {
    const message = JSON.parse(line);
    const bytes = Buffer.from(JSON.stringify({ jsonrpc: '2.0', id: message.id, result: message.params }) + '\\n');
    // Five-byte slices split the three-byte characters across stdout chunks.
    for (let at = 0; at < bytes.length; at += 5) {
      process.stdout.write(bytes.subarray(at, at + 5));
      await new Promise(resolve => setTimeout(resolve, 1));
    }
  });
`;

test('a multi-byte payload split across stdout chunks is decoded intact', { timeout: 20_000 }, async t => {
  const driver = spawnNdjsonChild({ args: ['--input-type=module', '-e', splitWriteSource], timeoutMs: 15_000 });
  t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
  const text = '诊断'.repeat(200);
  const response = await driver.request('echo', { text });
  assert.equal(response.result.text, text);
  assert.doesNotMatch(response.result.text, /\uFFFD/u);
});

test('teardown settles for a child that was already terminated by a signal', { timeout: 10_000 }, async t => {
  const driver = spawnNdjsonChild({ args: ['--input-type=module', '-e', 'setInterval(() => {}, 1000);'], timeoutMs: 60_000 });
  t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
  driver.child.kill('SIGKILL');
  await new Promise(resolve => { driver.child.once('close', resolve); });
  assert.equal(driver.child.exitCode, null);
  assert.equal(driver.child.signalCode, 'SIGKILL');
  const startedAt = Date.now();
  await stopNdjsonChild(driver.child, 5_000);
  assert.ok(Date.now() - startedAt < 2_000, 'teardown must not wait out the whole grace period');
});
