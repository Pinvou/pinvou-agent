/* eslint-disable no-promise-executor-return -- Promise executors adapt callback APIs whose registration handles are intentionally ignored. */
import assert from 'node:assert/strict';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import test from 'node:test';
import { spawnNdjsonChild, stopNdjsonChild } from './helpers/ndjson-child-driver.mjs';

const WRAPPER = fileURLToPath(new URL(
  '../src-tauri/resources/common/bundle/mcp-servers/browser-wrapper.mjs',
  import.meta.url,
));
const SESSION_ID = 'host-core-lifecycle-test';
const SESSION_TOKEN = '0123456789abcdef';

function atomicWriteJson(path, value) {
  const temporary = `${path}.${process.pid}.tmp`;
  writeFileSync(temporary, JSON.stringify(value));
  renameSync(temporary, path);
}

// Same contract as browser_wrapper_windows_lifecycle.test.mjs: call sites wait
// for cross-process observables (tombstones, request files, host counters)
// whose only requirement is to eventually appear, so the default budget
// absorbs loaded CI runners instead of pinning scheduler speed.
async function waitUntil(predicate, message, timeoutMs = 10_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await sleep(10);
  }
  assert.fail(typeof message === 'function' ? message() : message);
}

function createFakeHost(root) {
  const requestDirectory = join(root, 'host-requests');
  const handled = new Set();
  const state = {
    mode: 'normal',
    workspaceRunning: false,
    prepareCalls: 0,
    coreCalls: 0,
    committedEffects: 0,
    terminalError: 'browser/control-lease-lost',
    lastCoreRequestId: null,
    lastRequest: null,
    failure: null,
  };

  const respond = (request, response) => {
    const responsePath = join(
      requestDirectory,
      `${SESSION_TOKEN}-${request.request_id}.response`,
    );
    atomicWriteJson(responsePath, {
      protocol_version: request.protocol_version,
      request_id: request.request_id,
      idempotency_key: request.idempotency_key,
      ...response,
    });
  };

  const heldCoreRequests = [];

  const timer = setInterval(() => {
    if (!existsSync(requestDirectory) || state.failure) return;
    try {
      for (const name of readdirSync(requestDirectory)) {
        if (!name.endsWith('.json') || handled.has(name)) continue;
        let raw;
        try {
          raw = readFileSync(join(requestDirectory, name), 'utf8');
        } catch (error) {
          // The wrapper removes a request file when it publishes a cancellation
          // tombstone, and two legs deliberately wait for exactly that removal.
          // A tick that readdir'd a name which then vanished must treat it as
          // "nothing to handle yet" instead of a terminal host failure, exactly
          // like tests/helpers/browser-wrapper-host-fixture.mjs does.
          if (['ENOENT', 'EPERM', 'EACCES', 'EBUSY'].includes(error?.code)) continue;
          throw error;
        }
        const request = JSON.parse(raw);
        handled.add(name);
        state.lastRequest = request;

        if (request.operation === 'prepare') {
          state.prepareCalls += 1;
          state.workspaceRunning = true;
          respond(request, { ok: true, result: { ready: true } });
          continue;
        }

        if (request.operation !== 'core_tool') {
          respond(request, { ok: false, error: `unexpected operation: ${request.operation}` });
          continue;
        }

        state.coreCalls += 1;
        state.lastCoreRequestId = request.request_id;
        if (state.mode === 'blocked-core') {
          heldCoreRequests.push(request);
          continue;
        }
        if (state.mode === 'mismatched-acknowledgement') {
          state.committedEffects += 1;
          respond(request, {
            ok: false,
            error: 'browser/host-ledger-rejected',
            idempotency_key: `${request.idempotency_key}-forged`,
          });
          continue;
        }
        if (state.mode === 'lifecycle-failure' || !state.workspaceRunning) {
          respond(request, { ok: false, error: 'browser/workspace-unavailable' });
          continue;
        }
        if (state.mode === 'terminal-failure-after-effect') {
          state.committedEffects += 1;
          respond(request, { ok: false, error: state.terminalError });
          continue;
        }
        if (state.mode === 'commit-without-response') {
          state.committedEffects += 1;
          continue;
        }

        state.committedEffects += 1;
        respond(request, {
          ok: true,
          result: { content: [{ type: 'text', text: 'host core ok' }] },
        });
      }
    } catch (error) {
      state.failure = error;
    }
  }, 5);

  return {
    state,
    stopWorkspace() {
      state.workspaceRunning = false;
    },
    releaseBlockedCore() {
      for (const request of heldCoreRequests.splice(0)) {
        state.committedEffects += 1;
        respond(request, {
          ok: true,
          result: { content: [{ type: 'text', text: 'host core ok' }] },
        });
      }
    },
    close() {
      clearInterval(timer);
      if (state.failure) throw state.failure;
    },
  };
}

function driveWrapper(root, env = {}) {
  const driver = spawnNdjsonChild({
    args: [WRAPPER, '@pinvou/browser-core', join(root, 'cdp-port.json')],
    env: {
      ...process.env,
      PINVOU3_BROWSER_SESSION_ID: SESSION_ID,
      PINVOU3_BROWSER_SESSION_TOKEN: SESSION_TOKEN,
      ...env,
    },
    // Spawn-heavy path (worker + wrapper + fake-MCP startup) under
    // --test-concurrency=4: the driver's 10s default expired on saturated
    // runners in the sibling windows file (documented flake history), so the
    // legs here get the same 15s headroom. Leg-specific overrides (45s)
    // still win.
    timeoutMs: 15_000,
    collectResponses: true,
  });
  return {
    ...driver,
    stderr: driver.stderrText,
    frames: driver.responses,
    requestWithId(method, params = {}) {
      const request = driver.startRequest(method, params);
      return {
        ...request,
        stopWaiting: () => driver.dropRequest(request.id),
      };
    },
  };
}

async function initializeWrapper(wrapper, clientName) {
  const initialized = await wrapper.request('initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: clientName, version: '0' },
  });
  wrapper.notify('notifications/initialized');
  return initialized;
}

// Independent teardown legs: a throwing host.close() or a failing
// post-shutdown assertion must neither skip child termination and directory
// removal nor replace the primary body failure.
// Not cleanupBrowserFixture on purpose: that helper folds the primary into
// the AggregateError it throws, while these legs must keep rethrowing the
// primary body failure as the leg's own reported error after logging the
// teardown diagnostics - a different surfacing contract.
async function finishLeg({ primary, host, wrapper, root, checks = [] }) {
  const errors = [];
  try { host.close(); } catch (error) { errors.push(error); }
  try { await stopNdjsonChild(wrapper.child); } catch (error) { errors.push(error); }
  for (const check of checks) {
    try { check(); } catch (error) { errors.push(error); }
  }
  try {
    rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  } catch (error) { errors.push(error); }
  if (primary) {
    for (const error of errors) {
      console.error('host core teardown failed after a primary failure', error);
    }
    throw primary;
  }
  if (errors.length) {
    throw new AggregateError(errors, 'host core fixture teardown failed');
  }
}

test('same Host Core wrapper recovers once after host stop without retrying committed failures', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-lifecycle-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root);

  let primary;
  try {
    const initialized = await initializeWrapper(wrapper, 'host-core-lifecycle-test');
    assert.equal(initialized.result.serverInfo.name, 'pinvou-browser-core');

    const first = await wrapper.request('tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(first.result.content[0].text, 'host core ok');
    assert.deepEqual(
      [host.state.prepareCalls, host.state.coreCalls, host.state.committedEffects],
      [1, 1, 1],
    );
    const caller = host.state.lastRequest;
    assert.equal(caller.caller_pid, wrapper.child.pid);
    assert.match(caller.wrapper_instance_nonce, /^[0-9a-f]{32}$/);
    const heartbeatPath = join(
      root,
      'host-requests',
      `${SESSION_TOKEN}-${caller.wrapper_instance_nonce}.heartbeat`,
    );
    assert.equal(existsSync(heartbeatPath), true);
    const firstHeartbeat = JSON.parse(readFileSync(heartbeatPath, 'utf8'));
    assert.deepEqual(
      {
        kind: firstHeartbeat.kind,
        sessionId: firstHeartbeat.session_id,
        sessionToken: firstHeartbeat.session_token,
        callerPid: firstHeartbeat.caller_pid,
        nonce: firstHeartbeat.wrapper_instance_nonce,
      },
      {
        kind: 'host_caller_heartbeat',
        sessionId: SESSION_ID,
        sessionToken: SESSION_TOKEN,
        callerPid: caller.caller_pid,
        nonce: caller.wrapper_instance_nonce,
      },
    );
    await waitUntil(
      () => JSON.parse(readFileSync(heartbeatPath, 'utf8')).heartbeat_at >
        firstHeartbeat.heartbeat_at,
      () => `the live wrapper did not renew its instance heartbeat: ${wrapper.stderr()}`,
      4_500,
    );

    // Simulate browser_stop in Tauri while this Engine-owned wrapper remains alive.
    host.stopWorkspace();
    const beforeRecoveryEffects = host.state.committedEffects;
    const recovered = await wrapper.request('tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(recovered.result.content[0].text, 'host core ok');
    assert.deepEqual(
      [host.state.prepareCalls, host.state.coreCalls],
      [2, 3],
      'the stale call fails before dispatch, then exactly one prepare and one retry run',
    );
    assert.equal(
      host.state.committedEffects - beforeRecoveryEffects,
      1,
      'the recovered logical tool commits only once',
    );

    host.state.mode = 'lifecycle-failure';
    const beforeRepeatedFailure = { ...host.state };
    const failed = await wrapper.request('tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.match(failed.error.message, /^browser\/workspace-unavailable/);
    assert.equal(host.state.prepareCalls - beforeRepeatedFailure.prepareCalls, 1);
    assert.equal(host.state.coreCalls - beforeRepeatedFailure.coreCalls, 2);
    assert.equal(host.state.committedEffects, beforeRepeatedFailure.committedEffects);
    await sleep(100);
    assert.equal(
      host.state.coreCalls - beforeRepeatedFailure.coreCalls,
      2,
      'a repeated lifecycle failure must not start an unbounded retry loop',
    );

    // The repeated lifecycle failure invalidated the cache. Preparation is
    // allowed, but a lease error after a simulated commit must never retry.
    host.state.mode = 'terminal-failure-after-effect';
    for (const [index, terminalError] of [
      'browser/control-lease-lost',
      'browser/native-surface-missing',
      'browser/wkwebview-javascript-callback-closed',
    ].entries()) {
      host.state.terminalError = terminalError;
      const beforeTerminalFailure = { ...host.state };
      const terminalFailure = await wrapper.request('tools/call', {
        name: 'list_pages',
        arguments: {},
      });
      assert.equal(terminalFailure.error.message, terminalError);
      assert.equal(
        host.state.prepareCalls - beforeTerminalFailure.prepareCalls,
        index === 0 ? 1 : 0,
      );
      assert.equal(host.state.coreCalls - beforeTerminalFailure.coreCalls, 1);
      assert.equal(host.state.committedEffects - beforeTerminalFailure.committedEffects, 1);
    }
    assert.equal(
      existsSync(join(root, 'last-error.json')),
      false,
      'action failures and pure transport termination must not become persistent availability errors',
    );
  } catch (error) { primary = error; }
  await finishLeg({
    primary,
    host,
    wrapper,
    root,
    checks: [() => {
      if (!host.state.lastRequest?.wrapper_instance_nonce) return;
      assert.equal(existsSync(join(
        root,
        'host-requests',
        `${SESSION_TOKEN}-${host.state.lastRequest.wrapper_instance_nonce}.heartbeat`,
      )), false, 'graceful shutdown must revoke the wrapper instance heartbeat');
    }],
  });
});

test('Host Core cancellation writes a durable tombstone for an in-flight native tool', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-cancel-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root);

  let primary;
  try {
    await initializeWrapper(wrapper, 'host-core-cancel-test');
    host.state.mode = 'blocked-core';

    const call = wrapper.requestWithId('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'button-1' },
    });
    // Cancellation intentionally suppresses the JSON-RPC response. Prevent
    // the harness timeout from becoming an unhandled rejection while the
    // wrapper is stopped in finally.
    void call.response.catch(() => {});
    await waitUntil(
      () => typeof host.state.lastCoreRequestId === 'string',
      'the fake host never observed the core_tool request',
    );

    wrapper.notify('notifications/cancelled', { requestId: call.id });
    const stem = `${SESSION_TOKEN}-${host.state.lastCoreRequestId}`;
    const tombstonePath = join(root, 'host-requests', `${stem}.cancelled`);
    const requestPath = join(root, 'host-requests', `${stem}.json`);
    // Tombstone publication and request-file removal are independent effects
    // with no ordering guarantee between them, so wait for both before asserting.
    await waitUntil(
      () => existsSync(tombstonePath) && !existsSync(requestPath),
      'the wrapper did not publish a cancellation tombstone and remove the unclaimed request',
    );
    assert.equal(existsSync(requestPath), false, 'an unclaimed request should be removed');
    const tombstone = JSON.parse(readFileSync(tombstonePath, 'utf8'));
    call.stopWaiting();
    assert.equal(tombstone.kind, 'host_request_cancelled');
    assert.equal(tombstone.reason, 'client-cancelled');
    assert.equal(tombstone.request_id, host.state.lastCoreRequestId);
    assert.equal(host.state.committedEffects, 0);
    assert.equal(
      wrapper.frames.some((frame) => frame.id === call.id),
      false,
      'no stdout frame may answer a cancelled request id',
    );
    await sleep(100);
    assert.equal(
      existsSync(join(root, 'last-error.json')),
      false,
      'ordinary MCP cancellation must not persist a browser availability error',
    );
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});

test('Host Core stdin shutdown tombstones an in-flight native tool before exit', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-stdin-shutdown-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root);

  let primary;
  try {
    await initializeWrapper(wrapper, 'host-core-stdin-shutdown-test');
    host.state.mode = 'blocked-core';

    const call = wrapper.requestWithId('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'button-before-shutdown' },
    });
    void call.response.catch(() => {});
    await waitUntil(
      () => typeof host.state.lastCoreRequestId === 'string',
      'the fake host never observed the core_tool request',
    );
    wrapper.child.stdin.end();

    const stem = `${SESSION_TOKEN}-${host.state.lastCoreRequestId}`;
    const tombstonePath = join(root, 'host-requests', `${stem}.cancelled`);
    await waitUntil(
      () => existsSync(tombstonePath),
      'stdin shutdown did not publish the in-flight host tombstone',
    );
    call.stopWaiting();
    if (wrapper.child.exitCode == null && wrapper.child.signalCode == null) {
      await Promise.race([
        new Promise((resolve) => wrapper.child.once('exit', resolve)),
        sleep(10_000, undefined, { ref: false }).then(() => { throw new Error('Host Core wrapper did not exit promptly'); }),
      ]);
    }
    assert.equal(JSON.parse(readFileSync(tombstonePath, 'utf8')).reason, 'client-cancelled');
    assert.equal(host.state.committedEffects, 0);
    assert.equal(
      existsSync(join(root, 'last-error.json')),
      false,
      'stdin closure must not persist a browser availability error',
    );
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});

test('Host Core mutation timeout is a non-retryable commit-unknown result', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-timeout-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root, {
    PINVOU3_BROWSER_HOST_CORE_REQUEST_TIMEOUT_MS: '100',
  });

  let primary;
  try {
    await initializeWrapper(wrapper, 'host-core-timeout-test');
    host.state.mode = 'commit-without-response';

    const before = {
      coreCalls: host.state.coreCalls,
      committedEffects: host.state.committedEffects,
    };
    const timedOut = await wrapper.request('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'committed-button' },
    });

    assert.equal(timedOut.result.isError, true);
    assert.equal(
      timedOut.result.structuredContent.errorCode,
      'browser/action-commit-unknown-after-host-timeout',
    );
    assert.equal(timedOut.result.structuredContent.actionCommitState, 'unknown');
    assert.equal(timedOut.result.structuredContent.actionMayHaveCommitted, true);
    assert.equal(timedOut.result.structuredContent.retryable, false);
    assert.equal(timedOut.result.structuredContent.toolName, 'click');
    assert.equal(timedOut.result.structuredContent.hostOperation, 'core_tool');
    assert.match(timedOut.result.content[0].text, /Do not repeat the action/);
    assert.equal(host.state.coreCalls - before.coreCalls, 1);
    assert.equal(host.state.committedEffects - before.committedEffects, 1);

    const stem = `${SESSION_TOKEN}-${host.state.lastCoreRequestId}`;
    await waitUntil(
      () => existsSync(join(root, 'host-requests', `${stem}.cancelled`)),
      'the timed-out mutation did not publish a host tombstone',
    );
    // A response the host publishes after the timeout tombstone must be
    // quarantined: the wrapper keeps sweeping the response path while the
    // tombstone exists, so a late response can never be consumed as a fresh
    // result by this or a later request.
    const lateResponsePath = join(root, 'host-requests', `${stem}.response`);
    atomicWriteJson(lateResponsePath, {
      protocol_version: 3,
      request_id: host.state.lastCoreRequestId,
      idempotency_key: `${SESSION_TOKEN}/${host.state.lastCoreRequestId}`,
      ok: true,
      result: { content: [{ type: 'text', text: 'late host core ok' }] },
    });
    await waitUntil(
      () => !existsSync(lateResponsePath),
      'a host response published after the timeout tombstone must be quarantined',
      4_000,
    );
    await sleep(250);
    assert.equal(host.state.coreCalls - before.coreCalls, 1, 'timeout must not redispatch');

    host.state.mode = 'normal';
    const followingRead = await wrapper.request('tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(followingRead.result.content[0].text, 'host core ok');
    assert.equal(
      existsSync(join(root, 'last-error.json')),
      false,
      'a transport timeout and its later recovery must not poison the next conversation',
    );
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});

test('Host Core tab-navigation uncertainty is a structured non-retryable outcome', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-navigation-unknown-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root);

  let primary;
  try {
    await initializeWrapper(wrapper, 'host-core-navigation-unknown-test');
    host.state.mode = 'terminal-failure-after-effect';
    host.state.terminalError =
      'browser/action-commit-unknown-after-tab-navigation: final create CAS was rejected';

    const before = {
      coreCalls: host.state.coreCalls,
      committedEffects: host.state.committedEffects,
    };
    const outcome = await wrapper.request('tools/call', {
      name: 'new_page',
      arguments: { url: 'https://navigation-unknown.example/' },
    });

    assert.equal(outcome.result.isError, true);
    assert.equal(
      outcome.result.structuredContent.errorCode,
      'browser/action-commit-unknown-after-tab-navigation',
    );
    assert.equal(outcome.result.structuredContent.actionCommitState, 'unknown');
    assert.equal(outcome.result.structuredContent.retryable, false);
    assert.equal(outcome.result.structuredContent.hostOperation, 'core_tool');
    assert.equal(host.state.coreCalls - before.coreCalls, 1);
    assert.equal(host.state.committedEffects - before.committedEffects, 1);
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});
test('Host Core never dispatches a queued request cancelled before its turn', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-queued-cancel-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root);
  let primary;

  try {
    await initializeWrapper(wrapper, 'host-core-queued-cancel-test');
    host.state.mode = 'blocked-core';

    const first = wrapper.requestWithId('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'button-in-flight' },
    });
    void first.response.catch(() => {});
    await waitUntil(
      () => typeof host.state.lastCoreRequestId === 'string',
      'the fake host never observed the first core_tool request',
    );
    assert.equal(host.state.coreCalls, 1);

    // The second call is queued behind the blocked first one, so cancelling it
    // now must keep it out of the host entirely: suppressing only the eventual
    // stdout response would still let a native click reach a real page.
    const queued = wrapper.requestWithId('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'button-cancelled-while-queued' },
    });
    void queued.response.catch(() => {});
    wrapper.notify('notifications/cancelled', { requestId: queued.id });
    // stdin is consumed in order, so an answered ping proves the wrapper has
    // already processed the cancellation notification.
    await wrapper.request('ping', {});

    host.state.mode = 'normal';
    host.releaseBlockedCore();
    await waitUntil(
      () => host.state.committedEffects === 1,
      'the unblocked first request was never answered',
    );
    await sleep(300);

    assert.equal(
      host.state.coreCalls,
      1,
      'a request cancelled while still queued must never be dispatched to the host',
    );
    assert.equal(
      host.state.committedEffects,
      1,
      'only the first request may commit; the cancelled queued request commits nothing',
    );
    assert.equal(
      wrapper.frames.some((frame) => frame.id === queued.id),
      false,
      'no stdout frame may answer a cancelled request id',
    );
    first.stopWaiting();
    queued.stopWaiting();
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});

test('Host Core never redispatches a committed mutation whose host acknowledgement is mismatched', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-mismatched-ack-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root);
  let primary;

  try {
    await initializeWrapper(wrapper, 'host-core-mismatched-ack-test');
    host.state.mode = 'mismatched-acknowledgement';
    const before = {
      coreCalls: host.state.coreCalls,
      committedEffects: host.state.committedEffects,
    };

    const outcome = await wrapper.request('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'forged-acknowledgement' },
    });

    // Host Core has no structured commit-unknown result for a malformed
    // acknowledgement (the structured outcome exists on the Windows proxy
    // path), so the pinned contract here is that the possibly-committed
    // mutation is never replayed and never reported as a success.
    assert.equal(outcome.result, undefined, 'a mismatched acknowledgement must not become a result');
    assert.match(outcome.error.message, /idempotency_key/);
    assert.equal(
      host.state.coreCalls - before.coreCalls,
      1,
      'the committed mutation must never be redispatched',
    );
    assert.equal(host.state.committedEffects - before.committedEffects, 1);
    await sleep(250);
    assert.equal(host.state.coreCalls - before.coreCalls, 1);
    assert.equal(
      existsSync(join(root, 'last-error.json')),
      false,
      'an unusable acknowledgement is not a persistent availability error',
    );
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});

test('Host Core shutdown runs one barrier even when a second trigger arrives', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-shutdown-reentry-'));
  mkdirSync(root, { recursive: true });
  const host = createFakeHost(root);
  const wrapper = driveWrapper(root, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
  let primary;

  try {
    await initializeWrapper(wrapper, 'host-core-shutdown-reentry-test');
    host.state.mode = 'blocked-core';

    const call = wrapper.requestWithId('tools/call', {
      name: 'click',
      arguments: { pageId: 0, uid: 'button-before-double-shutdown' },
    });
    void call.response.catch(() => {});
    await waitUntil(
      () => typeof host.state.lastCoreRequestId === 'string',
      'the fake host never observed the core_tool request',
    );

    // stdin closure and SIGTERM are two independent shutdown triggers. The
    // second one must reuse the barrier the first one published instead of
    // running the shutdown body (and its process.exit) a second time.
    wrapper.child.stdin.end();
    wrapper.child.kill('SIGTERM');
    if (wrapper.child.exitCode == null && wrapper.child.signalCode == null) {
      await Promise.race([
        new Promise((resolve) => wrapper.child.once('exit', resolve)),
        sleep(10_000, undefined, { ref: false }).then(() => {
          throw new Error('Host Core wrapper did not exit promptly');
        }),
      ]);
    }
    call.stopWaiting();

    const entered = wrapper.stderr().split('"phase":"shutdown-entered"').length - 1;
    assert.equal(
      entered,
      1,
      'a second shutdown trigger must reuse the first barrier, not start a second shutdown body',
    );
    assert.equal(host.state.committedEffects, 0);
  } catch (error) { primary = error; }
  await finishLeg({ primary, host, wrapper, root });
});

test('Host Core request timeout clamps every out-of-range configuration to 25000ms', async () => {
  // One leg per rejected configuration, driven concurrently so the four
  // 25-second product timeouts overlap instead of adding up.
  await Promise.all(['0', '49', '25001', 'abc'].map(async (configured) => {
    const root = mkdtempSync(join(tmpdir(), 'pinvou-host-core-timeout-clamp-'));
    mkdirSync(root, { recursive: true });
    const host = createFakeHost(root);
    const wrapper = driveWrapper(root, {
      PINVOU3_BROWSER_HOST_CORE_REQUEST_TIMEOUT_MS: configured,
    });
    let primary;

    try {
      await initializeWrapper(wrapper, `host-core-timeout-clamp-${configured}`);
      host.state.mode = 'commit-without-response';
      const timedOut = await wrapper.request(
        'tools/call',
        { name: 'click', arguments: { pageId: 0, uid: `clamp-${configured}` } },
        { timeoutMs: 45_000 },
      );
      assert.equal(
        timedOut.result.structuredContent.errorCode,
        'browser/action-commit-unknown-after-host-timeout',
      );
      assert.match(
        timedOut.result.structuredContent.hostError,
        /exceeded 25000ms/,
        `PINVOU3_BROWSER_HOST_CORE_REQUEST_TIMEOUT_MS=${configured} must clamp to 25000ms`,
      );
    } catch (error) { primary = error; }
    await finishLeg({ primary, host, wrapper, root });
  }));
});

