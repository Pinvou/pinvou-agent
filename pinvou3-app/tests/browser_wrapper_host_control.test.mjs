// FIXTURE SELF-TESTS — these legs provide NO product protection.
//
// Every leg here exercises tests/helpers/browser-wrapper-host-fixture.mjs and the fixture-scope teardown scaffolding only. No production module
// (src-tauri/resources/common/bundle/mcp-servers/browser-wrapper.mjs or
// browser-wrapper-protocol.mjs) is imported, read or spawned, so no regression
// in the wrapper can turn any of them red. They must not be counted as wrapper
// coverage; the wrapper-level guarantees live in
// browser_wrapper_host_core_lifecycle.test.mjs (cross-platform) and
// browser_wrapper_windows_lifecycle.test.mjs (win32-gated). The wrapper-level versions of these mechanics are win32-gated in browser_wrapper_windows_lifecycle.test.mjs.
import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { spawn } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';
import { FixtureScope, OWNED_DIRECTORY_REMOVAL } from './helpers/fixture-scope.mjs';
import {
  createBrowserWrapperHost,
  HOST_POLL_INTERVAL_MS,
  HOST_REFRESH_DEADLINE_MS,
} from './helpers/browser-wrapper-host-fixture.mjs';

const SESSION_ID = 'control-test';
const SESSION_TOKEN = 'test-token';

function heldBarrier() {
  const shared = new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT);
  const view = new Int32Array(shared);
  Atomics.store(view, 0, 1);
  return { shared, release() { Atomics.store(view, 0, 0); Atomics.notify(view, 0); } };
}

// Independent teardown legs: the scope close and the owned directory removal
// both run even when the other rejects, so a rejecting close can neither skip
// fs.rm nor replace the primary body failure.
async function closeOwned(root, scope) {
  const errors = [];
  try { await scope.close(); } catch (error) { errors.push(error); }
  try { await fs.rm(root, OWNED_DIRECTORY_REMOVAL); } catch (error) { errors.push(error); }
  return errors;
}

// A teardown failure is surfaced only when the primary run was green; it can
// never mask the original failure.
// Not cleanupBrowserFixture on purpose: closeOwned returns the raw teardown
// error list for the caller to compose (surfaceTeardown decides
// primary-preserving rethrow vs aggregate, and fixture() needs the list for
// setup-failure cleanup), while the helper owns its own throw.
function surfaceTeardown(primary, teardownErrors) {
  if (primary) {
    for (const error of teardownErrors) console.error('host control teardown failed after a primary failure', error);
    throw primary;
  }
  if (teardownErrors.length) throw new AggregateError(teardownErrors, 'host control fixture teardown failed');
}

async function fixture(options) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'host-control-'));
  const scope = new FixtureScope();
  const files = { root, workspacePath: path.join(root, 'workspace.json'),
    portPath: path.join(root, 'port.json'), auditPath: path.join(root, 'audit.jsonl') };
  await fs.writeFile(files.auditPath, '');
  try {
    const host = await createBrowserWrapperHost(files, { sessionId: SESSION_ID, sessionToken: SESSION_TOKEN }, { scope, ...options });
    return { host, scope, files, close: () => closeOwned(root, scope) };
  } catch (error) {
    const cleanupErrors = await closeOwned(root, scope);
    if (cleanupErrors.length) {
      throw new AggregateError([error, ...cleanupErrors], 'host control fixture setup and cleanup failed', { cause: error });
    }
    throw error;
  }
}

async function waitFor(predicate, message = 'worker did not reach the expected state') {
  const end = performance.now() + 5000;
  while (!await predicate()) {
    assert.ok(performance.now() < end, message);
    await sleep(10);
  }
}

async function exists(target) {
  try { await fs.access(target); return true; } catch { return false; }
}

// The fixture's own request artifact contract, independent of any wrapper.
function hostRequest(requestId, operation) {
  return { protocol_version: 3, request_id: requestId, idempotency_key: requestId, operation };
}

async function publishHostRequest(root, request) {
  const directory = path.join(root, 'host-requests');
  await fs.mkdir(directory, { recursive: true });
  const temporary = path.join(directory, `${request.request_id}.json.${process.pid}.tmp`);
  await fs.writeFile(temporary, JSON.stringify(request));
  await fs.rename(temporary, path.join(directory, `${request.request_id}.json`));
  return path.join(directory, `${SESSION_TOKEN}-${request.request_id}.response`);
}

test('pending directory I/O does not block control, and stop waits for the owned I/O', async () => {
  const barrier = heldBarrier();
  const f = await fixture({ requestReadBarrier: barrier.shared, phaseDiagnostics: true });
  let primary;
  try {
    await waitFor(() => f.host.diagnostic().phase === 'directory');
    await f.host.deferOperation('prepare', true);
    assert.ok((await f.host.snapshot()).deferredOperations.has('prepare'));
    let stopped = false;
    const closing = f.host.close().then(() => { stopped = true; });
    await sleep(100);
    assert.equal(stopped, false, 'stop must not acknowledge while directory I/O is still owned');
    barrier.release();
    await closing;
  } catch (error) { primary = error; }
  barrier.release();
  surfaceTeardown(primary, await f.close());
});

test('late configure acknowledgement keeps stale mutations rejected but cannot prevent owned retirement', async () => {
  const barrier = heldBarrier();
  const f = await fixture({ configurationReplyBarrier: barrier.shared, phaseDiagnostics: true });
  let primary;
  try {
    await assert.rejects(f.host.deferOperation('prepare', true), /configure acknowledgement timed out/u);
    barrier.release();
    await assert.rejects(f.host.setPreparePublishesWorkspace(false), /stale configuration revision/u);
    await f.host.close();
  } catch (error) { primary = error; }
  barrier.release();
  surfaceTeardown(primary, await f.close());
});

// The wrapper-level versions of the next cases drive the real Windows hosted
// proxy and stay win32-gated. These cover the same fixture mechanics without a
// wrapper, so they run on macOS and Linux CI too.
test('missing filesystem notifications still service host requests through the fallback poll', async () => {
  const f = await fixture({ watchRequests: false });
  let primary;
  try {
    const responsePath = await publishHostRequest(f.files.root, hostRequest('fallback-prepare', 'prepare'));
    await waitFor(() => exists(responsePath), 'the fallback poll never answered a request without fs.watch');
    const response = JSON.parse(await fs.readFile(responsePath, 'utf8'));
    assert.equal(response.ok, true);
    assert.equal(response.result.ready, true);
    assert.equal((await f.host.snapshot()).prepareCalls, 1);
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('a transient EACCES read of a request file does not kill the fake host', {
  skip: process.getuid?.() === 0 ? 'root reads a mode-000 file without EACCES' : false,
}, async () => {
  const f = await fixture({});
  let primary;
  try {
    const directory = path.join(f.files.root, 'host-requests');
    await fs.mkdir(directory, { recursive: true });
    const denied = path.join(directory, 'denied.json');
    await fs.writeFile(denied, JSON.stringify(hostRequest('denied', 'prepare')));
    await fs.chmod(denied, 0o000);
    const responsePath = await publishHostRequest(f.files.root, hostRequest('after-eacces', 'prepare'));
    try {
      await waitFor(() => exists(responsePath),
        'one transient EACCES read must not stop the host from servicing later requests');
      assert.equal((await f.host.snapshot()).failure, null,
        'a documented transient read failure must not become a terminal host failure');
    } finally { await fs.chmod(denied, 0o600); }
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('the fallback poll leaves many attempts inside one product host-refresh deadline', () => {
  // browser-wrapper.mjs: WINDOWS_TRUSTED_INPUT_REFRESH_TIMEOUT_MS is
  // 750 - 250 - 100 = 400ms and is not overridable from tests. A fallback poll
  // that only fits a handful of attempts inside it turns one cold filesystem
  // read into a wrapper-level host-request timeout.
  assert.equal(HOST_REFRESH_DEADLINE_MS, 400);
  assert.ok(HOST_POLL_INTERVAL_MS * 8 <= HOST_REFRESH_DEADLINE_MS,
    `a ${HOST_POLL_INTERVAL_MS}ms fallback poll leaves too few attempts inside the ${HOST_REFRESH_DEADLINE_MS}ms product deadline`);
});

test('a genuinely withheld host refresh is never counted as an accepted reply', async () => {
  const f = await fixture({});
  let primary;
  try {
    await f.host.deferOperation('refresh_agent_input', true);
    await publishHostRequest(f.files.root, hostRequest('withheld-refresh', 'refresh_agent_input'));
    assert.throws(() => f.host.waitForInputRefreshesWhileBlocked(1, { timeoutMs: 500 }),
      /blocked observer did not receive real input refresh replies/u,
      'idle worker progress must not count as a successful authorization reply');
    const state = await f.host.snapshot();
    assert.equal(state.operationCalls.get('refresh_agent_input') || 0, 0,
      'a withheld request must never be recorded as handled');
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('a synchronously blocked observer cannot starve the worker-owned host input refresh', async () => {
  const f = await fixture({});
  let primary;
  try {
    const requestDirectory = path.join(f.files.root, 'host-requests');
    await fs.mkdir(requestDirectory, { recursive: true });
    const ready = path.join(f.files.root, 'writer-ready');
    // A separate process publishes the requests, exactly as the real wrapper
    // does, so nothing here depends on this thread's event loop.
    const writer = spawn(process.execPath, ['--input-type=module', '-e', `
      import fs from 'node:fs';
      const dir = ${JSON.stringify(requestDirectory)};
      fs.writeFileSync(${JSON.stringify(ready)}, 'ready');
      for (let index = 0; index < 40; index += 1) {
        const id = 'blocked-refresh-' + index;
        const temporary = dir + '/' + id + '.json.tmp';
        fs.writeFileSync(temporary, JSON.stringify({
          protocol_version: 3, request_id: id, idempotency_key: id, operation: 'refresh_agent_input',
        }));
        fs.renameSync(temporary, dir + '/' + id + '.json');
        await new Promise(resolve => setTimeout(resolve, 20));
      }
    `], { stdio: 'ignore' });
    try {
      await waitFor(() => exists(ready), 'the request writer never became ready');
      let observerTicked = false;
      const pendingTick = setImmediate(() => { observerTicked = true; });
      try {
        const replies = f.host.waitForInputRefreshesWhileBlocked(2, { minBlockedMs: 300, timeoutMs: 5_000 });
        assert.equal(observerTicked, false, 'the coordinator must stay synchronously blocked');
        assert.ok(replies.blockedMs >= 300);
        assert.ok(replies.after - replies.before >= 2,
          'the worker must really answer input refreshes while the observer is blocked');
      } finally { clearImmediate(pendingTick); }
    } finally { writer.kill('SIGKILL'); }
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});
