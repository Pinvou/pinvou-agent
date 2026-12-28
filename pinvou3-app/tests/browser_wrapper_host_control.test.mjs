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
  atomicWriteJson,
  createBrowserWrapperHost,
  createFakeHostModel,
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

async function fixture(options, sessionToken = SESSION_TOKEN) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'host-control-'));
  const scope = new FixtureScope();
  const files = { root, workspacePath: path.join(root, 'workspace.json'),
    portPath: path.join(root, 'port.json'), auditPath: path.join(root, 'audit.jsonl') };
  await fs.writeFile(files.auditPath, '');
  try {
    const host = await createBrowserWrapperHost(files, { sessionId: SESSION_ID, sessionToken }, { scope, ...options });
    return { host, scope, files, sessionToken, close: () => closeOwned(root, scope) };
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
function hostRequest(requestId, operation, extra = {}) {
  return { protocol_version: 3, request_id: requestId, idempotency_key: requestId, operation, ...extra };
}

async function publishHostRequest(root, request) {
  const directory = path.join(root, 'host-requests');
  await fs.mkdir(directory, { recursive: true });
  const temporary = path.join(directory, `${request.request_id}.json.${process.pid}.tmp`);
  await fs.writeFile(temporary, JSON.stringify(request));
  await fs.rename(temporary, path.join(directory, `${request.request_id}.json`));
  return path.join(directory, `${request.session_token || SESSION_TOKEN}-${request.request_id}.response`);
}

async function publishAndAwait(root, request) {
  const responsePath = await publishHostRequest(root, request);
  await waitFor(() => exists(responsePath), `request ${request.request_id} was not answered`);
  const response = JSON.parse(await fs.readFile(responsePath, 'utf8'));
  await fs.unlink(responsePath);
  return response;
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
  skip: (process.platform === 'win32' || process.getuid?.() === 0)
    ? 'win32 read-only attribute and root do not produce mode-000 EACCES' : false,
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

test('atomicWriteJson retries transient win32 rename locks asynchronously and writes exact JSON', async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'host-write-retry-'));
  try {
    for (const code of ['EBUSY', 'EACCES', 'EPERM']) {
      const target = path.join(root, `${code}.json`);
      const value = { code, nested: { ok: true, list: [1, 2, 3] } };
      const lockError = Object.assign(new Error(`transient ${code}`), { code });
      let attempts = 0;
      const delays = [];
      let eventLoopTurned = false;
      setTimeout(() => { eventLoopTurned = true; }, 1);
      const started = performance.now();
      await atomicWriteJson(target, value, {
        platform: 'win32',
        renameImpl: async (from, to) => {
          attempts += 1;
          if (attempts <= 2) throw lockError;
          assert.equal(eventLoopTurned, true, 'backoff must yield the event loop between rename attempts');
          return fs.rename(from, to);
        },
        sleepImpl: async delayMs => {
          delays.push(delayMs);
          return sleep(delayMs);
        },
      });
      const elapsed = performance.now() - started;
      assert.equal(attempts, 3);
      assert.deepEqual(delays, [7, 13]);
      assert.ok(elapsed >= 15, `two backoff sleeps of 7ms and 13ms must take ~20ms, took ${elapsed}ms`);
      assert.deepEqual(JSON.parse(await fs.readFile(target, 'utf8')), value);
    }
    assert.deepEqual((await fs.readdir(root)).sort((left, right) => left.localeCompare(right)),
      ['EACCES.json', 'EBUSY.json', 'EPERM.json']);
  } finally { await fs.rm(root, { recursive: true, force: true }); }
});

test('atomicWriteJson bounds win32 lock retries and never retries non-transient or non-win32 errors', async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'host-write-no-retry-'));
  try {
    const target = path.join(root, 'target.json');
    const cases = [
      { label: 'win32 ENOENT', platform: 'win32', code: 'ENOENT', expectedAttempts: 1, expectedDelays: [] },
      { label: 'darwin EACCES', platform: 'darwin', code: 'EACCES', expectedAttempts: 1, expectedDelays: [] },
      { label: 'linux EBUSY', platform: 'linux', code: 'EBUSY', expectedAttempts: 1, expectedDelays: [] },
      { label: 'win32 persistent EBUSY', platform: 'win32', code: 'EBUSY', expectedAttempts: 5, expectedDelays: [7, 13, 23, 37] },
    ];
    for (const entry of cases) {
      const failure = Object.assign(new Error(entry.label), { code: entry.code });
      let attempts = 0;
      const delays = [];
      await assert.rejects(atomicWriteJson(target, { label: entry.label }, {
        platform: entry.platform,
        renameImpl: async () => { attempts += 1; throw failure; },
        sleepImpl: async delayMs => { delays.push(delayMs); },
      }), error => error === failure);
      assert.equal(attempts, entry.expectedAttempts, entry.label);
      assert.deepEqual(delays, entry.expectedDelays, entry.label);
      assert.deepEqual(await fs.readdir(root), [], `${entry.label} must clean up its temp file`);
    }
  } finally { await fs.rm(root, { recursive: true, force: true }); }
});

test('concurrent atomicWriteJson calls to the same path do not collide on temp names', async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'host-write-concurrent-'));
  try {
    const target = path.join(root, 'shared.json');
    await Promise.all(Array.from({ length: 8 }, (_, index) => atomicWriteJson(target, { index })));
    const written = JSON.parse(await fs.readFile(target, 'utf8'));
    assert.ok(Number.isInteger(written.index) && written.index >= 0 && written.index < 8);
    assert.deepEqual(await fs.readdir(root), ['shared.json']);
  } finally { await fs.rm(root, { recursive: true, force: true }); }
});

test('poll() recovers from transient win32 rename locks without latching state.failure or replaying side effects', async () => {
  const runModel = async renameImpl => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), 'host-poll-retry-'));
    const fixture = {
      root,
      workspacePath: path.join(root, 'workspace.json'),
      auditPath: path.join(root, 'audit.jsonl'),
    };
    await fs.writeFile(fixture.auditPath, '');
    const model = createFakeHostModel(fixture, { sessionId: SESSION_ID, sessionToken: SESSION_TOKEN },
      false, undefined, false, { platform: 'win32', renameImpl });
    await fs.writeFile(path.join(root, 'host-requests', 'retry-prepare.json'),
      JSON.stringify(hostRequest('retry-prepare', 'prepare')));
    const responsePath = path.join(root, 'host-requests', `${SESSION_TOKEN}-retry-prepare.response`);
    return { root, model, fixture, responsePath };
  };

  let failBudget = 2;
  let renameAttempts = 0;
  const recovered = await runModel(async (from, to) => {
    renameAttempts += 1;
    if (failBudget > 0) {
      failBudget -= 1;
      throw Object.assign(new Error('transient workspace lock'), { code: 'EBUSY' });
    }
    return fs.rename(from, to);
  });
  try {
    await waitFor(() => exists(recovered.responsePath), 'model did not answer after transient rename locks');
    await sleep(50);
    assert.equal(recovered.model.state.failure, null);
    assert.ok(renameAttempts >= 3, 'rename was retried past the two injected EBUSY failures');
    assert.equal(recovered.model.state.prepareCalls, 1, 'retry must not replay handled request side effects');
    assert.equal(recovered.model.state.operationCalls.get('prepare'), 1);
    assert.equal(JSON.parse(await fs.readFile(recovered.responsePath, 'utf8')).ok, true);
    await recovered.model.close();
  } finally {
    await recovered.model.close().catch(() => {});
    await fs.rm(recovered.root, { recursive: true, force: true });
  }

  const latched = await runModel(async () => {
    throw Object.assign(new Error('permanent lock'), { code: 'EBUSY' });
  });
  try {
    await waitFor(() => latched.model.state.failure !== null, 'persistent rename lock never latched state.failure');
    assert.equal(latched.model.state.failure.code, 'EBUSY');
    await assert.rejects(latched.model.close(), /permanent lock/u);
  } finally {
    await latched.model.close().catch(() => {});
    await fs.rm(latched.root, { recursive: true, force: true });
  }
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
  const token = '0123456789abcdef';
  const f = await fixture({}, token);
  let primary;
  try {
    const requestDirectory = path.join(f.files.root, 'host-requests');
    await fs.mkdir(requestDirectory, { recursive: true });
    const prepare = await publishAndAwait(f.files.root, {
      ...hostRequest('prepare-for-blocked-refresh', 'prepare'), session_id: SESSION_ID, session_token: token,
    });
    assert.equal(prepare.ok, true);
    const lease = (await f.host.snapshot()).currentLease;
    assert.ok(lease);
    const begin = await publishAndAwait(f.files.root, {
      ...hostRequest('begin-for-blocked-refresh', 'begin_agent_operation', { session_id: SESSION_ID, session_token: token, ...lease }),
    });
    assert.equal(begin.ok, true);
    const refreshRequests = Array.from({ length: 40 }, (_, index) => ({
      ...hostRequest(`blocked-refresh-${index}`, 'refresh_agent_input', {
        session_id: SESSION_ID, session_token: token, ...lease,
      }),
    }));
    const ready = path.join(f.files.root, 'writer-ready');
    // A separate process publishes the requests, exactly as the real wrapper
    // does, so nothing here depends on this thread's event loop.
    const writer = spawn(process.execPath, ['--input-type=module', '-e', `
      import fs from 'node:fs';
      const dir = ${JSON.stringify(requestDirectory)};
      const requests = ${JSON.stringify(refreshRequests)};
      fs.writeFileSync(${JSON.stringify(ready)}, 'ready');
      for (const request of requests) {
        const id = request.request_id;
        const temporary = dir + '/' + id + '.json.tmp';
        fs.writeFileSync(temporary, JSON.stringify(request));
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

const HEX_TOKEN = '0123456789abcdef';
const SECOND_TAB_TOKEN = 'bbbbbbbbbbbbbbbb';

async function preparedTwoTabLease(f) {
  const prepared = await publishAndAwait(f.files.root, {
    ...hostRequest('prepare-lease-suite', 'prepare'), session_id: SESSION_ID, session_token: f.sessionToken,
  });
  assert.equal(prepared.ok, true);
  const initial = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));
  const workspace = {
    ...initial,
    revision: initial.revision + 1,
    tabs: [...initial.tabs, { token: SECOND_TAB_TOKEN, target_id: 'target-b-2' }],
  };
  await fs.writeFile(f.files.workspacePath, JSON.stringify(workspace));
  const activation = await publishAndAwait(f.files.root, {
    ...hostRequest('activate-initial', 'activate_tab', {
      tab_token: workspace.active_tab, session_id: SESSION_ID, session_token: f.sessionToken,
    }),
  });
  assert.equal(activation.ok, true);
  return { activation: activation.result, workspaceBeforeActivate: workspace };
}

function leaseAssertion(sessionToken, lease) {
  return {
    session_id: SESSION_ID,
    session_token: sessionToken,
    tab_token: lease.tabToken,
    target_id: lease.targetId,
    revision: lease.revision,
    lease: lease.lease,
  };
}

test('tombstones win over pre-existing and later request JSON, are consumed, and stop late-response sweeps', async () => {
  const barrier = new Int32Array(new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT));
  const f = await fixture({ requestReadBarrier: barrier.buffer }, HEX_TOKEN);
  let primary;
  try {
    const { activation } = await preparedTwoTabLease(f);
    const begin = await publishAndAwait(f.files.root, hostRequest('begin-before-cancel', 'begin_agent_operation', {
      ...leaseAssertion(HEX_TOKEN, activation), caller_pid: process.pid, wrapper_instance_nonce: '1'.repeat(32),
    }));
    assert.equal(begin.ok, true);
    const workspaceBefore = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));

    // Park the poller inside the read barrier so both cancelled artifacts and
    // their request JSON are visible in one readdir scan.
    Atomics.store(barrier, 0, 1);
    await waitFor(() => f.host.diagnostic().phase === 'directory', 'poller did not park in directory scan');
    await sleep(50);
    const directory = path.join(f.files.root, 'host-requests');
    const stems = ['cancel-tombstone-first', 'cancel-json-first'];
    for (const stem of stems) {
      const requestId = stem;
      const payload = {
        ...hostRequest(requestId, 'close_tab', {
          ...leaseAssertion(HEX_TOKEN, activation),
          tab_token: activation.tabToken,
          authorization_tab_token: activation.tabToken,
          caller_pid: process.pid,
          wrapper_instance_nonce: '1'.repeat(32),
        }),
      };
      const tombstone = {
        kind: 'host_request_cancelled',
        protocol_version: 3,
        request_id: requestId,
        reason: 'client-cancelled',
      };
      const artifactStem = `${HEX_TOKEN}-${stem}`;
      const cancelledName = `${artifactStem}.cancelled`;
      const requestName = `${artifactStem}.json`;
      const responseName = `${artifactStem}.response`;
      const writeOrder = stem === 'cancel-tombstone-first'
        ? [[cancelledName, tombstone], [requestName, payload], [responseName, { ok: true, stale: true }]]
        : [[requestName, payload], [cancelledName, tombstone], [responseName, { ok: true, stale: true }]];
      for (const [fileName, body] of writeOrder) {
        await fs.writeFile(path.join(directory, fileName), JSON.stringify(body));
      }
    }
    Atomics.store(barrier, 0, 0);
    Atomics.notify(barrier, 0);
    await waitFor(async () => {
      for (const stem of stems) {
        const artifactStem = `${HEX_TOKEN}-${stem}`;
        for (const suffix of ['.cancelled', '.json', '.response']) {
          if (await exists(path.join(directory, `${artifactStem}${suffix}`))) return false;
        }
      }
      return true;
    }, 'host never consumed tombstones and their request/response files');
    assert.equal((await f.host.snapshot()).operationCalls.get('close_tab') || 0, 0,
      'a tombstoned close_tab must never be dispatched');
    assert.equal(JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8')).tabs.length, workspaceBefore.tabs.length);
    // Longer than the wrapper's 500ms quarantine sweep period: the tombstone
    // stays gone and no late response reappears for the sweep to loop on.
    await sleep(600);
    for (const stem of stems) {
      const artifactStem = `${HEX_TOKEN}-${stem}`;
      assert.equal(await exists(path.join(directory, `${artifactStem}.cancelled`)), false);
      assert.equal(await exists(path.join(directory, `${artifactStem}.json`)), false);
      assert.equal(await exists(path.join(directory, `${artifactStem}.response`)), false);
    }
    const state = await f.host.snapshot();
    assert.equal(state.failure, null);
    assert.equal(state.operationCalls.get('close_tab') || 0, 0);
    for (const stem of stems) assert.ok(state.consumedTombstones.includes(`${HEX_TOKEN}-${stem}.cancelled`), `consumed tombstone recorded for ${stem}`);
  } catch (error) { primary = error; }
  Atomics.store(barrier, 0, 0);
  Atomics.notify(barrier, 0);
  surfaceTeardown(primary, await f.close());
});

test('activate_tab updates workspace active_tab and revision and supports subsequent leased dispatch', async () => {
  const f = await fixture({}, HEX_TOKEN);
  let primary;
  try {
    const { activation: first } = await preparedTwoTabLease(f);
    const before = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));
    const activation = await publishAndAwait(f.files.root, hostRequest('activate-second-tab', 'activate_tab', {
      tab_token: SECOND_TAB_TOKEN, session_id: SESSION_ID, session_token: HEX_TOKEN,
    }));
    assert.equal(activation.ok, true);
    const lease = activation.result;
    assert.equal(lease.tabToken, SECOND_TAB_TOKEN);
    assert.equal(lease.owner, 'agent');
    assert.match(lease.lease, /^[0-9a-f]{32}$/);
    assert.notEqual(lease.lease, first.lease);
    assert.ok(lease.revision > before.revision, 'activation revision must strictly increase');
    const onDisk = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));
    assert.equal(onDisk.active_tab, SECOND_TAB_TOKEN);
    assert.equal(onDisk.revision, lease.revision);
    // Same check browser-wrapper.mjs ensureDispatchActive performs before dispatch.
    assert.equal(onDisk.active_tab, lease.tabToken);

    const assertion = leaseAssertion(HEX_TOKEN, lease);
    const assertResponse = await publishAndAwait(f.files.root, hostRequest('assert-after-activate', 'assert_host_lease', assertion));
    assert.equal(assertResponse.ok, true);
    const begin = await publishAndAwait(f.files.root, hostRequest('begin-after-activate', 'begin_agent_operation', assertion));
    assert.equal(begin.ok, true);
    const inputRefresh = await publishAndAwait(f.files.root, hostRequest('refresh-input-after-activate', 'refresh_agent_input', assertion));
    assert.equal(inputRefresh.ok, true);
    const operationRefresh = await publishAndAwait(f.files.root, hostRequest('refresh-op-after-activate', 'refresh_agent_operation', assertion));
    assert.equal(operationRefresh.ok, true);
    const end = await publishAndAwait(f.files.root, hostRequest('end-after-activate', 'end_agent_operation', assertion));
    assert.equal(end.ok, true);
    const lateRefresh = await publishAndAwait(f.files.root, hostRequest('refresh-after-end', 'refresh_agent_operation', assertion));
    assert.equal(lateRefresh.ok, false, 'a refresh after end_agent_operation must be rejected like real host');
    assert.match(lateRefresh.error, /agent-operation-refresh-rejected/);
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('CAS lease fields are validated for assert, begin, refresh and close_tab while end is best-effort', async () => {
  const f = await fixture({}, HEX_TOKEN);
  let primary;
  try {
    const { activation } = await preparedTwoTabLease(f);
    const valid = leaseAssertion(HEX_TOKEN, activation);
    const assertBadLease = await publishAndAwait(f.files.root, hostRequest('bad-lease-assert', 'assert_host_lease', {
      ...valid, lease: 'e'.repeat(32),
    }));
    assert.equal(assertBadLease.ok, false);
    assert.match(assertBadLease.error, /browser host lease expired/);

    const assertBadTab = await publishAndAwait(f.files.root, hostRequest('bad-tab-assert', 'assert_host_lease', {
      ...valid, tab_token: SECOND_TAB_TOKEN,
    }));
    assert.equal(assertBadTab.ok, false);

    const beginStaleRevision = await publishAndAwait(f.files.root, hostRequest('stale-begin', 'begin_agent_operation', {
      ...valid, revision: valid.revision - 1,
    }));
    assert.equal(beginStaleRevision.ok, false);
    assert.match(beginStaleRevision.error, /tool execution was blocked/);

    const beginOk = await publishAndAwait(f.files.root, hostRequest('good-begin', 'begin_agent_operation', valid));
    assert.equal(beginOk.ok, true);
    const refreshBadLease = await publishAndAwait(f.files.root, hostRequest('bad-refresh', 'refresh_agent_input', {
      ...valid, lease: 'd'.repeat(32),
    }));
    assert.equal(refreshBadLease.ok, false);
    assert.match(refreshBadLease.error, /agent-input-refresh-rejected/);
    const missingLeaseField = await publishAndAwait(f.files.root, hostRequest('missing-lease', 'assert_host_lease', {
      session_id: SESSION_ID, session_token: HEX_TOKEN,
      tab_token: valid.tab_token, target_id: valid.target_id, revision: valid.revision,
    }));
    assert.equal(missingLeaseField.ok, false);
    assert.match(missingLeaseField.error, /missing capability token/);

    const workspaceBefore = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));
    const mismatchAuthorization = await publishAndAwait(f.files.root, hostRequest('mismatch-close-auth', 'close_tab', {
      ...valid,
      tab_token: SECOND_TAB_TOKEN,
      authorization_tab_token: valid.tab_token,
    }));
    assert.equal(mismatchAuthorization.ok, false);
    assert.equal(mismatchAuthorization.error, 'close-tab authorization_tab_token must match the target tab');
    const closeStaleRevision = await publishAndAwait(f.files.root, hostRequest('stale-close', 'close_tab', {
      ...valid,
      tab_token: SECOND_TAB_TOKEN,
      authorization_tab_token: valid.tab_token,
      revision: valid.revision - 1,
    }));
    assert.equal(closeStaleRevision.ok, false);
    assert.equal(JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8')).tabs.length, workspaceBefore.tabs.length);

    // mod.rs:1564-1568: well-formed end payloads never fail CAS checks; only
    // malformed lease fields are rejected by native_lease_from_request.
    const staleEnd = await publishAndAwait(f.files.root, hostRequest('stale-end', 'end_agent_operation', {
      ...valid, revision: valid.revision - 1,
    }));
    assert.equal(staleEnd.ok, true);
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('close_tab validates authorization and bumps workspace revision with active fallback', async () => {
  const f = await fixture({}, HEX_TOKEN);
  let primary;
  try {
    const { activation } = await preparedTwoTabLease(f);
    const assertion = leaseAssertion(HEX_TOKEN, activation);
    assert.equal((await publishAndAwait(f.files.root, hostRequest('begin-close', 'begin_agent_operation', assertion))).ok, true);
    const before = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));
    const closed = await publishAndAwait(f.files.root, hostRequest('valid-close', 'close_tab', {
      ...assertion,
      tab_token: activation.tabToken,
      authorization_tab_token: activation.tabToken,
    }));
    assert.equal(closed.ok, true);
    const after = JSON.parse(await fs.readFile(f.files.workspacePath, 'utf8'));
    assert.deepEqual(after.tabs.map(tab => tab.token), [SECOND_TAB_TOKEN]);
    assert.equal(after.active_tab, SECOND_TAB_TOKEN);
    assert.ok(after.revision > before.revision);
    const endAfterClose = await publishAndAwait(f.files.root, hostRequest('end-after-close', 'end_agent_operation', assertion));
    assert.equal(endAfterClose.ok, true, 'end_agent_operation after committed close must remain best-effort ok');
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('stopPolling stops only polling while close fully releases worker, CDP and process handles', async () => {
  const f = await fixture({}, HEX_TOKEN);
  let primary;
  try {
    assert.equal((await publishAndAwait(f.files.root, {
      ...hostRequest('prepare-stop-polling', 'prepare'), session_id: SESSION_ID, session_token: HEX_TOKEN,
    })).ok, true);
    await f.host.stopPolling();
    assert.equal(f.host.diagnostic().exited, false);
    assert.equal(f.files.cdp.listening, true);
    const responsePath = await publishHostRequest(f.files.root, hostRequest('after-stop-polling', 'prepare'));
    await sleep(120);
    assert.equal(await exists(responsePath), false, 'poller must not answer after stopPolling');
    await f.host.close();
    assert.equal(f.host.diagnostic().exited, true);
    assert.equal(f.files.cdp.listening, false);
  } catch (error) { primary = error; }
  surfaceTeardown(primary, await f.close());
});

test('a child process exits 0 naturally after host.close() without killing process groups', { timeout: 20_000 }, async () => {
  const helperUrl = new URL('./helpers/browser-wrapper-host-fixture.mjs', import.meta.url).href;
  const script = `
    import fs from 'node:fs';
    import os from 'node:os';
    import path from 'node:path';
    import { createBrowserWrapperHost } from ${JSON.stringify(helperUrl)};
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'host-close-exit-'));
    const fixture = {
      root,
      workspacePath: path.join(root, 'workspace.json'),
      portPath: path.join(root, 'port.json'),
      auditPath: path.join(root, 'audit.jsonl'),
    };
    fs.writeFileSync(fixture.auditPath, '');
    try {
      const host = await createBrowserWrapperHost(fixture, { sessionId: 'close-exit', sessionToken: '0123456789abcdef' });
      await host.close();
      process.stdout.write('CLOSED_DIAGNOSTIC=' + JSON.stringify(host.diagnostic()) + '\\n');
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  `;
  const scriptDir = await fs.mkdtemp(path.join(os.tmpdir(), 'host-close-entry-'));
  const scriptPath = path.join(scriptDir, 'entry.mjs');
  await fs.writeFile(scriptPath, script);
  const startedAt = Date.now();
  const child = spawn(process.execPath, [scriptPath], { stdio: ['ignore', 'pipe', 'pipe'] });
  let stdout = '';
  let stderr = '';
  child.stdout.on('data', chunk => { stdout += chunk; });
  child.stderr.on('data', chunk => { stderr += chunk; });
  let timer;
  try {
    const [code, signal] = await Promise.race([
      new Promise((resolve, reject) => {
        child.once('error', reject);
        child.once('close', (code, signal) => resolve([code, signal]));
      }),
      new Promise((resolve, reject) => {
        timer = setTimeout(() => {
          child.kill('SIGKILL');
          reject(new Error(`child did not exit after host.close(): ${stderr}`));
        }, 8_000);
      }),
    ]);
    assert.equal(code, 0, `child must exit 0 without leaked handles, signal=${signal}, stderr=${stderr}`);
    assert.equal(signal, null);
    assert.ok(Date.now() - startedAt < 6_000, `child should exit promptly after host.close(), took ${Date.now() - startedAt}ms`);
    const match = stdout.match(/CLOSED_DIAGNOSTIC=(\{.*\})/);
    assert.ok(match, `missing closed diagnostic in stdout: ${stdout}`);
    assert.equal(JSON.parse(match[1]).exited, true);
  } finally {
    clearTimeout(timer);
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    await fs.rm(scriptDir, { recursive: true, force: true });
  }
});
