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

const waitFor = async (predicate, deadlineMs = 5_000) => {
  const startedAt = Date.now();
  while (!predicate() && Date.now() - startedAt <= deadlineMs) {
    await new Promise(resolve => { setTimeout(resolve, 10); });
  }
  return predicate();
};

test('a malformed stdout line is surfaced without rejecting unrelated pending requests', { timeout: 10_000 }, async t => {
  const driver = spawnNdjsonChild({ args: ['--input-type=module', '-e', malformedSource], timeoutMs: 60_000 });
  t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
  // Attach the handlers before the child answers so no rejection is unhandled.
  const pending = [
    driver.request('hold', { privateFixtureValue: 'not-a-diagnostic-field' }, { timeoutMs: 1_500, label: 'held one' }),
    driver.request('hold', {}, { timeoutMs: 1_500, label: 'held two' }),
  ].map(request => request.then(() => null, error => error));
  driver.notify('garbage');
  assert.ok(await waitFor(() => driver.diagnostic().malformedLines === 1), 'the garbage line must be recorded');
  // A non-JSON line carries no id, so it belongs to no request: neither held
  // request may be torn down by it. They settle on their own deadline instead.
  assert.equal(driver.diagnostic().pendingRequests, 2, 'a malformed line must not reject unrelated pending requests');
  assert.deepEqual(driver.droppedLines(), [{
    error: driver.droppedLines()[0].error,
    line: 'NOT JSON AT ALL',
  }]);
  assert.match(driver.droppedLines()[0].error, /JSON/u);
  for (const error of await Promise.all(pending)) {
    assert.match(error.message, /^held (one|two) timed out after 1500ms /u);
  }
  assert.equal(driver.child.exitCode, null);
  assert.equal(driver.diagnostic().pendingRequests, 0);
  assert.deepEqual((await driver.request('echo', { afterMalformed: true })).result, { afterMalformed: true });
});

test('a malformed stdout line with nothing pending is still surfaced, not dropped', { timeout: 10_000 }, async t => {
  const driver = spawnNdjsonChild({ args: ['--input-type=module', '-e', malformedSource], timeoutMs: 60_000 });
  t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
  assert.deepEqual((await driver.request('echo', { warmup: true })).result, { warmup: true });
  driver.notify('garbage');
  assert.ok(await waitFor(() => driver.diagnostic().malformedLines === 1), 'the garbage line must be recorded');
  assert.equal(driver.diagnostic().pendingRequests, 0);
  const recorded = driver.droppedLines();
  assert.equal(recorded.length, 1, 'a malformed line with no pending waiter must still be recorded');
  assert.equal(recorded[0].line, 'NOT JSON AT ALL');
  assert.deepEqual((await driver.request('echo', { afterDroppedLine: true })).result, { afterDroppedLine: true });
});

const exitSource = `
  import { createInterface } from 'node:readline';
  createInterface({ input: process.stdin }).on('line', line => {
    const message = JSON.parse(line);
    if (message.method === 'hold') return;
    if (message.method === 'quit') process.exit(0);
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: message.id, result: message.params }) + '\\n');
  });
`;

test('a child that exits with a request pending fails promptly instead of timing out', { timeout: 20_000 }, async t => {
  const driver = spawnNdjsonChild({ args: ['--input-type=module', '-e', exitSource], timeoutMs: 60_000 });
  t.after(confirmedChildStopper(driver.child, stopNdjsonChild));
  // Attach the handler before the child exits so the rejection is never unhandled.
  const held = driver
    .request('hold', { privateFixtureValue: 'not-a-diagnostic-field' }, { timeoutMs: 60_000, label: 'held read' })
    .then(() => null, error => error);
  assert.deepEqual((await driver.request('echo', { ready: true })).result, { ready: true });
  const startedAt = Date.now();
  driver.notify('quit');
  const error = await held;
  const elapsed = Date.now() - startedAt;
  assert.match(error.message, /^ndjson child closed before answering request \d+; /u);
  assert.ok(elapsed < 10_000, `the child exit must be reported promptly, not after the 60s deadline (took ${elapsed}ms)`);
  assert.equal(error.childDiagnostic.exited, true);
  assert.equal(error.childDiagnostic.closed, true);
  assert.doesNotMatch(JSON.stringify(error.childDiagnostic), /privateFixtureValue|not-a-diagnostic-field/u);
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
