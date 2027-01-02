import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as sleep } from 'node:timers/promises';
import test from 'node:test';

const WRAPPER = process.env.BROWSER_WRAPPER_TEST_TARGET || fileURLToPath(new URL(
  '../src-tauri/resources/common/bundle/mcp-servers/browser-wrapper.mjs',
  import.meta.url,
));
const SESSION_ID = 'browser-shutdown-test';
const SESSION_TOKEN = '0123456789abcdef';
const SHUTTING_DOWN_ERROR = 'browser/wrapper-shutting-down: browser wrapper is shutting down';

const PLATFORM_PRELOAD = `
Object.defineProperty(process, 'platform', { value: 'win32' });
`;

const FAKE_MCP = String.raw`
import { appendFileSync, existsSync, readFileSync, writeFileSync } from 'node:fs';

const workspacePath = process.env.FAKE_BROWSER_WORKSPACE;
const modePath = process.env.FAKE_BROWSER_MCP_MODE;
const auditPath = process.env.FAKE_BROWSER_MCP_AUDIT;
const exitFilePath = process.env.FAKE_BROWSER_MCP_EXIT_FILE;
let input = '';

function audit(value) {
  appendFileSync(auditPath, JSON.stringify({ pid: process.pid, at: Date.now(), ...value }) + '\n');
}

function mode() {
  try { return JSON.parse(readFileSync(modePath, 'utf8')); } catch { return {}; }
}

function write(message) {
  process.stdout.write(JSON.stringify(message) + '\n');
}

function result(id, value) {
  write({ jsonrpc: '2.0', id, result: value });
}

audit({ kind: 'start' });
process.stdin.on('end', () => process.exit(0));
process.stdin.on('data', (chunk) => {
  input += chunk;
  let newline;
  while ((newline = input.indexOf('\n')) >= 0) {
    const line = input.slice(0, newline);
    input = input.slice(newline + 1);
    if (!line.trim()) continue;
    const message = JSON.parse(line);
    if (message.method === 'initialize') {
      result(message.id, {
        protocolVersion: message.params?.protocolVersion || '2024-11-05',
        capabilities: { tools: {} },
        serverInfo: { name: 'fake-shutdown-mcp', version: '0' },
      });
      continue;
    }
    if (message.method === 'tools/list') {
      result(message.id, {
        tools: [
          { name: 'list_pages', inputSchema: { type: 'object', properties: {} } },
          {
            name: 'select_page',
            inputSchema: {
              type: 'object',
              properties: { pageId: { type: 'number' } },
              required: ['pageId'],
            },
          },
          {
            name: 'click',
            annotations: { category: 'input' },
            inputSchema: {
              type: 'object',
              properties: {
                pageId: { type: 'number' },
                uid: { type: 'string' },
              },
              required: ['pageId', 'uid'],
            },
          },
          {
            name: 'big_payload',
            inputSchema: { type: 'object', properties: {} },
          },
        ],
      });
      continue;
    }
    if (message.method !== 'tools/call' || message.id == null) continue;

    const name = message.params?.name;
    const args = message.params?.arguments ?? {};
    audit({ kind: 'tool', name, args, requestId: message.id });
    if (name === 'big_payload') {
      // Payload size is controlled per test through the shared mode file.
      result(message.id, { content: [{ type: 'text', text: mode().bigPayload || '' }] });
      continue;
    }
    if (name === 'list_pages') {
      const workspace = JSON.parse(readFileSync(workspacePath, 'utf8'));
      const active = workspace.tabs.find((candidate) => candidate.token === workspace.active_tab);
      const pages = workspace.tabs.map((tab, index) => ({
        id: index + 1,
        target_id: tab.target_id,
        url: 'about:blank',
        title: 'Page ' + (index + 1),
        selected: tab.token === active?.token,
      }));
      result(message.id, {
        content: [{ type: 'text', text: '## Pages' }],
        structuredContent: { pages },
      });
      continue;
    }
    if (name === 'select_page') {
      result(message.id, { content: [{ type: 'text', text: 'selected' }] });
      continue;
    }
    if (name === 'click' && mode().hangClick) continue;
    result(message.id, { content: [{ type: 'text', text: 'ok:' + name + ':' + (args.uid || '') }] });
  }
});

if (exitFilePath) {
  setInterval(() => {
    if (!existsSync(exitFilePath)) return;
    const code = Number(readFileSync(exitFilePath, 'utf8').trim()) || 7;
    audit({ kind: 'exit', code });
    process.exit(code);
  }, 10);
}
`;

// Slow-but-steady stdout peer for the pacing pins. It re-reads at most
// CHUNK_BYTES per INTERVAL_MS from the wrapper's stdout pipe and echoes every
// byte to its own stdout, where the test parses it. It runs as a dedicated
// child process (POSIX passes the wrapper's stdout fd; win32 falls back to an
// in-process pacer) so a test-process pause cannot freeze the pipe for longer
// than the wrapper's 200ms drain quiet window and turn a progressing peer
// into an abandoned one.
const SLOW_PEER_READER = String.raw`
const CHUNK_BYTES = Number(process.env.SLOW_PEER_CHUNK_BYTES) || 16 * 1024;
const INTERVAL_MS = Number(process.env.SLOW_PEER_INTERVAL_MS) || 5;
// stdin stays paused: the interval explicitly pulls at most CHUNK_BYTES per
// tick, so the pipe keeps making steady progress (never tripping a 200ms
// quiet window) without ever keeping up with a shutdown rejection flood.
process.stdin.pause();
const pacer = setInterval(() => {
  const chunk = process.stdin.read(CHUNK_BYTES);
  if (chunk) process.stdout.write(chunk);
}, INTERVAL_MS);
process.stdin.on('end', () => {
  clearInterval(pacer);
  process.exit(0);
});
`;

function startSlowPeerReader(wrapper) {
  const chunks = [];
  // The test-side stream must stop consuming first; without 'data' listeners a
  // flowing stream would silently discard bytes the slow peer still needs.
  wrapper.child.stdout.pause();
  if (process.platform !== 'win32') {
    // POSIX: hand the wrapper's stdout pipe directly to the reader child by
    // sharing the stream object; the paused parent copy never consumes it.
    const reader = spawn(process.execPath, ['-e', SLOW_PEER_READER], {
      stdio: [wrapper.child.stdout, 'pipe', 'inherit'],
    });
    // A paused parent-side socket that was shared into the reader never
    // processes EOF, which would deadlock the wrapper child's 'close' event;
    // destroy the inert parent copy once the wrapper has exited.
    wrapper.child.once('exit', () => { wrapper.child.stdout.destroy(); });
    reader.stdout.on('data', (chunk) => chunks.push(chunk));
    const closed = new Promise((resolve) => { reader.once('close', resolve); });
    return {
      chunks,
      stop: () => { try { reader.kill(); } catch { /* already exited */ } },
      closed,
    };
  }
  // win32 cannot pass fds between processes: pace the read in-process. Keep
  // draining the readable until EOF after the wrapper closes: stopping the
  // pacer as soon as the child exit is observed would drop buffered bytes and
  // cut the final NDJSON line in half. Node's ChildProcess flushes an unused
  // stdio pipe on exit by calling stream.resume(); with no 'data' listener
  // that resumes straight into the void and discards whatever the paused
  // pacer has not consumed yet, so attach a sink before that nextTick flush.
  let stopped = false;
  let resolveClosed;
  const closed = new Promise((resolve) => { resolveClosed = resolve; });
  const drainRemaining = () => {
    let chunk;
    while ((chunk = wrapper.child.stdout.read()) !== null) chunks.push(chunk);
  };
  const finish = () => {
    if (stopped) return;
    stopped = true;
    clearInterval(pacer);
    drainRemaining();
    resolveClosed();
  };
  const pacer = setInterval(() => {
    const chunk = wrapper.child.stdout.read(16 * 1024);
    if (chunk) chunks.push(chunk);
  }, 5);
  wrapper.child.stdout.once('end', finish);
  wrapper.child.stdout.once('close', finish);
  wrapper.child.once('exit', () => {
    const sink = (chunk) => chunks.push(chunk);
    wrapper.child.stdout.on('data', sink);
  });
  wrapper.child.once('close', () => {
    const poll = () => {
      if (stopped) return;
      const chunk = wrapper.child.stdout.read();
      if (chunk) {
        chunks.push(chunk);
        setImmediate(poll);
        return;
      }
      if (wrapper.child.stdout.readableEnded || wrapper.child.stdout.destroyed) {
        finish();
      } else {
        setImmediate(poll);
      }
    };
    poll();
  });
  return {
    chunks,
    stop: () => {
      if (stopped) return;
      stopped = true;
      clearInterval(pacer);
    },
    closed,
  };
}

const CATALOG = {
  initializeResult: {
    protocolVersion: '2024-11-05',
    capabilities: { tools: {} },
    serverInfo: { name: 'fake-shutdown-mcp', version: '0' },
  },
  toolsListResult: {
    tools: [
      { name: 'list_pages', inputSchema: { type: 'object', properties: {} } },
      {
        name: 'select_page',
        inputSchema: {
          type: 'object',
          properties: { pageId: { type: 'number' } },
          required: ['pageId'],
        },
      },
      {
        name: 'click',
        annotations: { category: 'input' },
        inputSchema: {
          type: 'object',
          properties: {
            pageId: { type: 'number' },
            uid: { type: 'string' },
          },
          required: ['pageId', 'uid'],
        },
      },
      { name: 'big_payload', inputSchema: { type: 'object', properties: {} } },
    ],
  },
};

function atomicWriteJson(path, value) {
  const temporary = `${path}.${process.pid}.${Math.random().toString(16).slice(2)}.tmp`;
  writeFileSync(temporary, JSON.stringify(value));
  renameSync(temporary, path);
}

function readAudit(path, { tolerateTruncatedTail = false } = {}) {
  if (!existsSync(path)) return [];
  const lines = readFileSync(path, 'utf8')
    .split(/\r?\n/)
    .filter(Boolean);
  if (tolerateTruncatedTail && lines.length > 0) {
    // A concurrently appending fixture child can leave a trailing partial line
    // during cleanup reads. Drop only an unparseable final line; a malformed
    // line anywhere else stays a hard error.
    try {
      JSON.parse(lines[lines.length - 1]);
    } catch {
      lines.pop();
    }
  }
  return lines.map((line) => JSON.parse(line));
}

function withTimeout(promise, timeoutMs, message) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => { reject(new Error(message)); }, timeoutMs);
    }),
  ]).finally(() => { clearTimeout(timer); });
}

async function waitUntil(predicate, message, timeoutMs = 3_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await sleep(10);
  }
  assert.fail(typeof message === 'function' ? message() : message);
}

/**
 * Run fixture teardown inside a test's finally block without masking the
 * original test failure: when the body already threw, cleanup problems are
 * logged but never replace the original error; with a clean body they still
 * throw so a broken fixture fails the test.
 */
async function safeCleanup(cleanup, bodyError) {
  try {
    await cleanup();
  } catch (cleanupError) {
    if (bodyError) {
      console.error(
        '[browser_wrapper_shutdown] cleanup error (original test failure preserved):',
        cleanupError,
      );
      return;
    }
    throw cleanupError;
  }
}

function assertNoLifecycleDiagnostics(wrapper) {
  const stderr = wrapper.stderrText();
  assert.equal(
    stderr.includes('lifecycle-diagnostic'),
    false,
    `lifecycle diagnostics must stay stderr-gated behind PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS=1; got: ${stderr.slice(-1000)}`,
  );
}

async function makeFixture() {
  const root = mkdtempSync(join(tmpdir(), 'pinvou-browser-shutdown-'));
  const binDirectory = join(root, 'pkg', 'build', 'src', 'bin');
  const workspaceDirectory = join(root, 'workspaces');
  mkdirSync(binDirectory, { recursive: true });
  mkdirSync(workspaceDirectory, { recursive: true });

  const mcpBin = join(binDirectory, 'fake-mcp.mjs');
  const workspacePath = join(workspaceDirectory, `${SESSION_TOKEN}.json`);
  const modePath = join(root, 'mcp-mode.json');
  const auditPath = join(root, 'mcp-audit.ndjson');
  const portPath = join(root, 'cdp-port.json');
  const exitFile = join(root, 'mcp-exit-code');
  const preloadPath = join(root, 'hosted-platform-preload.cjs');
  writeFileSync(mcpBin, FAKE_MCP);
  writeFileSync(join(root, 'pkg', 'catalog-shim.json'), JSON.stringify(CATALOG));
  writeFileSync(modePath, '{}');
  writeFileSync(auditPath, '');
  writeFileSync(preloadPath, PLATFORM_PRELOAD);
  atomicWriteJson(portPath, { port: 1, owner: 'app' });

  const cdp = createServer((request, response) => {
    if (request.url === '/json/version') {
      response.writeHead(200, { 'content-type': 'application/json' });
      response.end('{"webSocketDebuggerUrl":"ws://127.0.0.1/devtools/browser/fake"}');
    } else {
      response.writeHead(404);
      response.end();
    }
  });
  await new Promise((resolve, reject) => {
    cdp.once('error', reject);
    cdp.listen(0, '127.0.0.1', resolve);
  });
  atomicWriteJson(portPath, { port: cdp.address().port, owner: 'app' });

  return {
    root,
    mcpBin,
    workspacePath,
    modePath,
    auditPath,
    portPath,
    exitFile,
    preloadPath,
    cdp,
  };
}

function createFakeHost(fixture) {
  const requestDirectory = join(fixture.root, 'host-requests');
  const handled = new Set();
  const state = {
    generation: 0,
    deferBeginOperation: false,
    deferredBegins: [],
    receivedOperations: [],
    failure: null,
  };

  const respond = (request, response) => {
    atomicWriteJson(
      join(requestDirectory, `${SESSION_TOKEN}-${request.request_id}.response`),
      {
        protocol_version: request.protocol_version,
        request_id: request.request_id,
        idempotency_key: request.idempotency_key,
        ...response,
      },
    );
  };

  const publishWorkspace = () => {
    state.generation += 1;
    atomicWriteJson(fixture.workspacePath, {
      version: 2,
      mapping_authority: 'host',
      revision: state.generation,
      session_token: SESSION_TOKEN,
      active_tab: SESSION_TOKEN,
      tabs: [{ token: SESSION_TOKEN, target_id: 'target-shutdown-1' }],
    });
  };

  const timer = setInterval(() => {
    if (!existsSync(requestDirectory) || state.failure) return;
    try {
      for (const name of readdirSync(requestDirectory)) {
        if (!name.endsWith('.json') || handled.has(name)) continue;
        let raw;
        try {
          raw = readFileSync(join(requestDirectory, name), 'utf8');
        } catch (error) {
          if (!['ENOENT', 'EPERM', 'EACCES', 'EBUSY'].includes(error?.code)) throw error;
          continue;
        }
        const request = JSON.parse(raw);
        state.receivedOperations.push(request.operation);
        if (request.operation === 'begin_agent_operation' && state.deferBeginOperation) {
          if (state.deferredBegins.some((entry) => entry.request_id === request.request_id)) {
            continue;
          }
          handled.add(name);
          state.deferredBegins.push(request);
          continue;
        }
        handled.add(name);

        if (request.operation === 'prepare') {
          publishWorkspace();
          respond(request, { ok: true, result: { ready: true } });
          continue;
        }
        if (request.operation === 'activate_tab') {
          const workspace = JSON.parse(readFileSync(fixture.workspacePath, 'utf8'));
          const tab = workspace.tabs.find((candidate) => candidate.token === request.tab_token) ||
            workspace.tabs[0];
          respond(request, {
            ok: true,
            result: {
              sessionId: SESSION_ID,
              tabToken: tab.token,
              targetId: tab.target_id,
              revision: workspace.revision,
              owner: 'agent',
              lease: 'a'.repeat(32),
            },
          });
          continue;
        }
        if (request.operation === 'close_tab') {
          respond(request, { ok: true, result: {} });
          continue;
        }
        if ([
          'assert_host_lease',
          'begin_agent_operation',
          'refresh_agent_input',
          'refresh_agent_operation',
          'end_agent_operation',
        ].includes(request.operation)) {
          respond(request, { ok: true, result: { accepted: true } });
          continue;
        }
        respond(request, { ok: false, error: `unexpected operation: ${request.operation}` });
      }
    } catch (error) {
      state.failure = error;
    }
  }, 5);

  return {
    state,
    releaseDeferredBegins(outcome = { ok: false, error: 'browser/agent-operation-aborted' }) {
      for (const request of state.deferredBegins.splice(0)) {
        respond(request, outcome);
      }
    },
    close() {
      clearInterval(timer);
      if (state.failure) throw state.failure;
    },
  };
}

function driveWrapper(fixture, env = {}) {
  const child = spawn(process.execPath, [
    '--require',
    fixture.preloadPath,
    WRAPPER,
    fixture.mcpBin,
    fixture.portPath,
  ], {
    stdio: ['pipe', 'pipe', 'pipe'],
    env: {
      ...process.env,
      // Keep tests hermetic: ambient diagnostics, perf logging, and
      // NODE_OPTIONS must not change flags.
      PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '',
      PINVOU3_BROWSER_PERF_LOG: '',
      NODE_OPTIONS: '',
      PINVOU3_BROWSER_SESSION_ID: SESSION_ID,
      PINVOU3_BROWSER_SESSION_TOKEN: SESSION_TOKEN,
      FAKE_BROWSER_WORKSPACE: fixture.workspacePath,
      FAKE_BROWSER_MCP_MODE: fixture.modePath,
      FAKE_BROWSER_MCP_AUDIT: fixture.auditPath,
      FAKE_BROWSER_MCP_EXIT_FILE: fixture.exitFile,
      ...env,
    },
  });
  // Register the child on the fixture immediately: a test body that throws
  // between this spawn and assigning its own wrapper handle must still leave
  // the child reachable for cleanupFixture, or the orphan hangs the suite.
  fixture.wrapperChild = child;

  let lineBuffer = '';
  let stderr = '';
  const rawLines = [];
  const messages = [];
  const parseFailures = [];
  let closeInfo = null;

  child.stdout.on('data', (chunk) => {
    lineBuffer += chunk.toString('utf8');
    let newline;
    while ((newline = lineBuffer.indexOf('\n')) >= 0) {
      const line = lineBuffer.slice(0, newline);
      lineBuffer = lineBuffer.slice(newline + 1);
      rawLines.push(line);
      try {
        messages.push(JSON.parse(line));
      } catch (error) {
        parseFailures.push(`${line}: ${error.message}`);
      }
    }
  });
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  child.on('error', (error) => { stderr += `\n[test-spawn-error] ${error.message}\n`; });

  const closed = new Promise((resolve) => {
    child.once('close', (code, signal) => {
      closeInfo = { code, signal };
      resolve(closeInfo);
    });
  });

  return {
    child,
    messages,
    rawLines,
    parseFailures,
    stderrText: () => stderr,
    remainingStdout: () => lineBuffer,
    closeInfo: () => closeInfo,
    closed,
    send(message) {
      child.stdin.write(`${JSON.stringify(message)}\n`);
    },
    sendBatch(items) {
      child.stdin.write(items.map((item) => `${JSON.stringify(item)}\n`).join(''));
    },
    request(id, method, params = {}) {
      this.send({ jsonrpc: '2.0', id, method, params });
    },
    notify(method, params = {}) {
      this.send({ jsonrpc: '2.0', method, params });
    },
    responsesFor(id) {
      return this.messages.filter((message) => message && message.id === id);
    },
    async requestOnce(id, method, params = {}, timeoutMs = 8_000) {
      this.request(id, method, params);
      await waitUntil(
        () => this.responsesFor(id).length >= 1,
        () => `no response for id ${String(id)} (${method}); stderr: ${stderr}`,
        timeoutMs,
      );
      return this.responsesFor(id)[0];
    },
    waitForClose(timeoutMs = 10_000) {
      return withTimeout(
        closed,
        timeoutMs,
        `wrapper did not exit within ${timeoutMs}ms; stderr: ${stderr.slice(-2000)}`,
      );
    },
    async stop() {
      if (child.exitCode == null && child.signalCode == null) {
        try { child.kill('SIGKILL'); } catch { /* already exited */ }
        await withTimeout(closed, 2_000, 'wrapper close timeout after SIGKILL').catch(() => {});
      }
    },
  };
}

async function startHostedProxy(fixture, host, clientName, env = {}) {
  const wrapper = driveWrapper(fixture, env);
  await wrapper.requestOnce(1, 'initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: clientName, version: '0' },
  });
  wrapper.notify('notifications/initialized');
  const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
    name: 'list_pages',
    arguments: {},
  });
  assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);
  assert.equal(Array.isArray(warmUp.result?.structuredContent?.pages), true);
  return wrapper;
}

function triggerUpstreamExit(fixture, code = 7) {
  writeFileSync(fixture.exitFile, String(code));
}

function assertWellFormedNdjsonMessages(wrapper) {
  for (const message of wrapper.messages) {
    assert.ok(message && typeof message === 'object' && !Array.isArray(message));
    // The zero-non-JSON-bytes invariant stays strict, but a real upstream may
    // legitimately emit notification-shaped messages (method present, id
    // absent) that the wrapper forwards verbatim; only responses must own id.
    if (!Object.hasOwn(message, 'id')) {
      assert.ok(
        typeof message.method === 'string',
        `stdout message is neither a response nor a notification: ${JSON.stringify(message)}`,
      );
      continue;
    }
    assert.notEqual(message.id, null, 'notification/null-id response must never be emitted');
  }
}

function assertCleanNdjsonStdout(wrapper) {
  assert.deepEqual(wrapper.parseFailures, [], 'every stdout line must be complete JSON');
  assert.equal(wrapper.remainingStdout(), '', 'stdout must not end with partial non-newline bytes');
  assertWellFormedNdjsonMessages(wrapper);
}

/**
 * Paused-peer variants stop consuming stdout before shutdown and never resume,
 * so the local parse buffer can legitimately hold a truncated tail the dying
 * wrapper discarded. Assert the strong invariants that still hold there:
 * every delivered line was complete JSON and response-shaped.
 */
function assertCleanNdjsonUpToPause(wrapper) {
  assert.deepEqual(wrapper.parseFailures, [], 'every delivered stdout line must be complete JSON');
  assertWellFormedNdjsonMessages(wrapper);
}

async function cleanupFixture(fixture, host, ...wrappers) {
  try {
    for (const wrapper of wrappers.filter(Boolean)) {
      await wrapper.stop();
    }
    // The fake MCP child is only observable through the audit log: kill every
    // recorded live child pid so a wrapper killed mid-startup cannot orphan it.
    for (const entry of readAudit(fixture.auditPath, { tolerateTruncatedTail: true })) {
      if (entry.kind === 'start' && typeof entry.pid === 'number' && entry.pid !== process.pid) {
        try { process.kill(entry.pid, 'SIGKILL'); } catch { /* already exited */ }
      }
    }
  } finally {
    // The fixture-registered wrapper child is killed even when the test body
    // threw before assigning its own wrapper handle (startup failures): an
    // unkillled child would hold the suite open until the runner timeout.
    const orphanedChild = fixture.wrapperChild;
    fixture.wrapperChild = null;
    if (orphanedChild && orphanedChild.exitCode == null && orphanedChild.signalCode == null) {
      try { orphanedChild.kill('SIGKILL'); } catch { /* already exited */ }
      await withTimeout(
        new Promise((resolve) => { orphanedChild.once('close', resolve); }),
        2_000,
        'orphaned wrapper child did not close after SIGKILL',
      ).catch(() => {});
    }
    await new Promise((resolve) => { fixture.cdp.close(resolve); });
    try {
      host.close();
    } finally {
      rmSync(fixture.root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    }
  }
}

test('non-cancel shutdown rejects queued managed requests (id 0 and string ids) once before cleanup barrier release', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = await startHostedProxy(fixture, host, 'queued-shutdown-test');
    host.state.deferBeginOperation = true;

    wrapper.request('active-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'blocker-button' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    wrapper.sendBatch([
      { jsonrpc: '2.0', id: 0, method: 'tools/call', params: { name: 'click', arguments: { uid: 'queued-zero' } } },
      { jsonrpc: '2.0', id: 'req-abc', method: 'tools/call', params: { name: 'click', arguments: { uid: 'queued-string' } } },
      { jsonrpc: '2.0', id: 'req-queued-2', method: 'tools/call', params: { name: 'click', arguments: { uid: 'queued-two' } } },
      { jsonrpc: '2.0', method: 'notifications/progress', params: { progressToken: 'queued-notify', progress: 0.5 } },
    ]);
    await sleep(100);
    assert.equal(
      host.state.deferredBegins.length,
      1,
      'proxy queue must still be blocked behind the active operation before shutdown',
    );

    const startedAt = Date.now();
    triggerUpstreamExit(fixture, 7);

    const queuedIds = [0, 'req-abc', 'req-queued-2'];
    await waitUntil(
      () => queuedIds.every((id) => wrapper.responsesFor(id).length === 1),
      () => `queued work was not rejected promptly; got ${JSON.stringify(wrapper.messages)}; stderr: ${wrapper.stderrText()}`,
      2_500,
    );
    for (const id of queuedIds) {
      const responses = wrapper.responsesFor(id);
      assert.equal(responses.length, 1);
      assert.deepEqual(responses[0].error, {
        code: -32000,
        message: SHUTTING_DOWN_ERROR,
      });
    }
    assert.equal(
      wrapper.closeInfo(),
      null,
      'queued rejections must be emitted before the active cleanup barrier settles and before exit',
    );

    host.releaseDeferredBegins();
    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(outcome.code, 7);
    assert.equal(outcome.signal, null);
    assert.ok(Date.now() - startedAt < 10_000, 'shutdown from upstream exit must finish within 10s');

    assertCleanNdjsonStdout(wrapper);
    for (const id of [...queuedIds, 'active-blocker']) {
      assert.equal(wrapper.responsesFor(id).length, 1, `id ${String(id)} must be answered exactly once`);
    }
    const clicks = readAudit(fixture.auditPath)
      .filter((entry) => entry.kind === 'tool' && entry.name === 'click')
      .map((entry) => entry.args?.uid);
    assert.deepEqual(clicks, [], 'queued and unreached pre-dispatch work must never reach upstream');
    assertNoLifecycleDiagnostics(wrapper);
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('upstream exit during a delayed successful begin still settles the active dispatch and exits bounded', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'delayed-success-shutdown-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('success-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'success-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // The upstream child exits first while stdin stays open. Only after the
    // wrapper observed the stop (its exit handler cleared the child and raised
    // the shutdown barrier) does the host acknowledge the begin successfully.
    triggerUpstreamExit(fixture, 7);
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"shutdown-entered"'),
      () => `shutdown did not start after upstream exit; stderr: ${wrapper.stderrText().slice(-1000)}`,
      5_000,
    );

    const startedAt = Date.now();
    host.releaseDeferredBegins({ ok: true, result: { accepted: true } });
    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(
      outcome.code,
      7,
      `a delayed successful begin must not stall shutdown past the caller bound; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);

    // The never-dispatched click must be answered exactly once with an
    // ordinary failure: nothing was sent upstream, so a forged success or a
    // commit-unknown "do not repeat" outcome would both misreport the action.
    const responses = wrapper.responsesFor('success-blocker');
    assert.equal(
      responses.length,
      1,
      `active request must be answered exactly once; got ${JSON.stringify(wrapper.messages)}`,
    );
    assert.ok(
      responses[0].error,
      `never-dispatched request must fail, not report a committed result: ${JSON.stringify(responses[0])}`,
    );

    // The host operation begun before the exit must be released exactly once.
    const begins = host.state.receivedOperations
      .filter((operation) => operation === 'begin_agent_operation').length;
    const ends = host.state.receivedOperations
      .filter((operation) => operation === 'end_agent_operation').length;
    assert.equal(begins, 1, `expected exactly one begin_agent_operation; got ${begins}`);
    assert.equal(
      ends,
      1,
      `the begun host operation must be released exactly once; got ${ends} end_agent_operation(s)`,
    );

    const clicks = readAudit(fixture.auditPath)
      .filter((entry) => entry.kind === 'tool' && entry.name === 'click')
      .map((entry) => entry.args?.uid);
    assert.deepEqual(clicks, [], 'the never-dispatched click must not reach the stopped upstream');

    assertCleanNdjsonStdout(wrapper);
    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `delayed-success shutdown must run exactly one pass; got ${passStartedLines.length}`,
    );
    assert.ok(Date.now() - startedAt < 10_000, 'bounded exit must finish well within the caller bound');
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('post-shutdown stdin arrivals reject id 0 and id 52 once and never answer notifications', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = await startHostedProxy(fixture, host, 'post-shutdown-test');
    host.state.deferBeginOperation = true;

    wrapper.request('active-post', 'tools/call', {
      name: 'click',
      arguments: { uid: 'post-blocker-button' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not reach deferred host operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    wrapper.request(64, 'tools/call', { name: 'click', arguments: { uid: 'already-queued-64' } });
    await sleep(50);
    triggerUpstreamExit(fixture, 7);

    await waitUntil(
      () => wrapper.responsesFor(64).length === 1,
      () => `pre-shutdown queued request 64 was not rejected; stderr: ${wrapper.stderrText()}`,
      2_500,
    );
    assert.equal(wrapper.responsesFor(64)[0].error?.message, SHUTTING_DOWN_ERROR);

    wrapper.sendBatch([
      { jsonrpc: '2.0', id: 0, method: 'tools/call', params: { name: 'click', arguments: { uid: 'post-zero' } } },
      { jsonrpc: '2.0', id: 52, method: 'tools/call', params: { name: 'click', arguments: { uid: 'post-52' } } },
      { jsonrpc: '2.0', method: 'notifications/progress', params: { progressToken: 'post-progress', progress: 1 } },
      { jsonrpc: '2.0', method: 'tools/call', params: { name: 'click', arguments: { uid: 'post-idless-tool' } } },
    ]);

    await waitUntil(
      () => wrapper.responsesFor(0).length === 1 && wrapper.responsesFor(52).length === 1,
      () => `post-shutdown arrivals were not rejected; got ${JSON.stringify(wrapper.messages)}`,
      2_500,
    );

    host.releaseDeferredBegins();
    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(outcome.code, 7);
    assertCleanNdjsonStdout(wrapper);

    for (const id of [0, 52, 64]) {
      const responses = wrapper.responsesFor(id);
      assert.equal(responses.length, 1, `id ${id} must receive exactly one response`);
      assert.deepEqual(responses[0].error, { code: -32000, message: SHUTTING_DOWN_ERROR });
    }
    assert.equal(wrapper.responsesFor('active-post').length, 1);
    for (const message of wrapper.messages) {
      if (![1, 'warmup-pages'].includes(message.id)) {
        assert.ok(message.error, `expected only JSON-RPC errors after startup: ${JSON.stringify(message)}`);
      }
    }
    assertNoLifecycleDiagnostics(wrapper);
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('concurrent upstream exit, SIGTERM and stdin close run one clean shutdown without duplicate responses', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = await startHostedProxy(fixture, host, 'reentrant-shutdown-test', {
      PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1',
    });
    host.state.deferBeginOperation = true;

    wrapper.request('race-active', 'tools/call', {
      name: 'click',
      arguments: { uid: 'race-button' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      'race test active request did not block in host begin operation',
      5_000,
    );
    wrapper.sendBatch([
      { jsonrpc: '2.0', id: 0, method: 'tools/call', params: { name: 'click', arguments: { uid: 'race-zero' } } },
      { jsonrpc: '2.0', id: 'race-str', method: 'tools/call', params: { name: 'click', arguments: { uid: 'race-str' } } },
    ]);
    await sleep(50);

    // On win32 Node maps SIGTERM to TerminateProcess: the wrapper's SIGTERM
    // handler never runs and the process dies with exit code 1, so the
    // three-trigger race below is not portable. Windows exercises the portable
    // stdin-end trigger alone (a cancel flavor that exits 0); POSIX keeps the
    // concurrent upstream-exit + SIGTERM + stdin-end race unchanged.
    if (process.platform === 'win32') {
      wrapper.child.stdin.end();
    } else {
      triggerUpstreamExit(fixture, 7);
      wrapper.child.kill('SIGTERM');
      wrapper.child.stdin.end();
    }
    await sleep(200);
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(10_000);
    assert.ok(
      process.platform === 'win32' ? outcome.code === 0 : [0, 7, 143].includes(outcome.code),
      `unexpected exit outcome: ${JSON.stringify(outcome)}; stderr: ${wrapper.stderrText()}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);

    assertCleanNdjsonStdout(wrapper);
    const seen = new Set();
    for (const message of wrapper.messages) {
      const key = `${typeof message.id}:${String(message.id)}`;
      assert.equal(seen.has(key), false, `duplicate response for id ${String(message.id)}`);
      seen.add(key);
    }
    assert.equal(wrapper.responsesFor('race-active').length <= 1, true);
    const racePassLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      racePassLines.length,
      1,
      `concurrent triggers must run exactly one shutdown pass; got ${racePassLines.length}: ${racePassLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('deep non-primitive request ids cannot abort shutdown', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = await startHostedProxy(fixture, host, 'malformed-id-shutdown-test');
    host.state.deferBeginOperation = true;

    wrapper.request('malformed-active', 'tools/call', {
      name: 'click',
      arguments: { uid: 'malformed-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not block; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // A ~12KB deeply nested array id parses in JSON.parse but makes
    // JSON.stringify throw RangeError; it must never enter the queued rejection
    // pass or abort the shutdown body before cleanup/exit.
    const deepId = '['.repeat(6000) + '0' + ']'.repeat(6000);
    wrapper.child.stdin.write(
      `{"jsonrpc":"2.0","id":${deepId},"method":"tools/call",`
      + '"params":{"name":"click","arguments":{"uid":"deep-id"}}}\n',
    );
    await sleep(100);

    triggerUpstreamExit(fixture, 7);
    host.releaseDeferredBegins();
    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(outcome.code, 7);
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /Failed to serialize protocol message|shutdown pass failed|unhandled rejection|UnhandledPromiseRejection/i,
    );
    assertCleanNdjsonStdout(wrapper);
    const clicks = readAudit(fixture.auditPath)
      .filter((entry) => entry.kind === 'tool' && entry.name === 'click')
      .map((entry) => entry.args?.uid);
    assert.equal(clicks.includes('deep-id'), false, 'malformed id request must not reach upstream');
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS=1 traces lifecycle phases on stderr without polluting stdout or leaking secrets', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'diag', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const pages = await wrapper.requestOnce('diag-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(pages.result?.structuredContent?.pages?.length, 1);
    wrapper.child.stdin.end();

    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(outcome.code, 0);
    assertCleanNdjsonStdout(wrapper);

    const stderr = wrapper.stderrText();
    assert.ok(stderr.length > 0, 'diagnostics stderr must be non-empty on shutdown');
    const diagnosticLines = stderr.split(/\r?\n/).filter((line) => line.includes('lifecycle-diagnostic'));
    assert.ok(diagnosticLines.length > 0, 'expected lifecycle-diagnostic stderr traces');
    const phases = [];
    const allowedKeys = new Set([
      'phase',
      'monotonic_ms',
      'already_armed',
      'queued',
      'mapped',
      'awaiting_real_settlement',
    ]);
    for (const line of diagnosticLines) {
      const markerIndex = line.indexOf('lifecycle-diagnostic ');
      assert.notEqual(markerIndex, -1, `unexpected diagnostic format: ${line}`);
      const payload = JSON.parse(line.slice(markerIndex + 'lifecycle-diagnostic '.length));
      phases.push(payload.phase);
      assert.equal(typeof payload.phase, 'string');
      assert.equal(typeof payload.monotonic_ms, 'number');
      for (const key of Object.keys(payload)) {
        assert.ok(allowedKeys.has(key), `unexpected diagnostic field ${key}`);
        assert.ok(['string', 'number', 'boolean'].includes(typeof payload[key]));
      }
    }
    assert.ok(phases.includes('shutdown-entered'), `missing shutdown-entered phase: ${phases.join(',')}`);
    assert.ok(phases.includes('queued-work-rejected'), `missing queued-work-rejected phase: ${phases.join(',')}`);
    const diagnosticText = diagnosticLines.join('\n');
    assert.equal(diagnosticText.includes(SESSION_TOKEN), false, 'diagnostic fields must not contain session token');
    assert.equal(diagnosticText.includes('://'), false, 'diagnostic fields must not contain URLs');
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => cleanupFixture(fixture, host, wrapper), bodyError);
  }
});

test('happy-path sanity: initialize, ping and managed list_pages roundtrip before clean stdin shutdown', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture);
    const initialized = await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'happy-path', version: '0' },
    });
    assert.equal(initialized.result?.serverInfo?.name, 'fake-shutdown-mcp');
    wrapper.notify('notifications/initialized');

    const pong = await wrapper.requestOnce(2, 'ping');
    assert.deepEqual(pong.result, {});

    const pages = await wrapper.requestOnce(3, 'tools/call', { name: 'list_pages', arguments: {} });
    assert.equal(pages.result?.structuredContent?.pages?.length, 1);
    assert.equal(wrapper.child.exitCode, null);

    wrapper.child.stdin.end();
    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(outcome.code, 0);
    assertCleanNdjsonStdout(wrapper);
    assert.equal(wrapper.messages.length, 3);
    assertNoLifecycleDiagnostics(wrapper);
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => cleanupFixture(fixture, host, wrapper), bodyError);
  }
});

test('queued rejection flooding a full stdout still runs exactly one shutdown pass', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'flood-shutdown-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('flood-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'flood-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `flood blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // Each queued rejection line is ~136 bytes and the rejection pass yields
    // every 256 rejections, waiting for the queued backlog to fall under one
    // pipe high-water-mark (pausing stdout models the backpressured peer). A
    // peer that never drains freezes the backlog, so after the 200ms quiet
    // window the pass gives up: the unvisited queued work is marked rejected
    // without responding, the abandonment is logged with its count, and the
    // bounded final flush forces exit 1 instead of hanging on the wedged
    // write. The barrier published before the pass must absorb the
    // re-entries so exactly one shutdown body ever executes.
    const FLOOD_SIZE = 12_000;
    const floodBatch = [];
    for (let i = 0; i < FLOOD_SIZE; i += 1) {
      floodBatch.push({
        jsonrpc: '2.0',
        id: `flood-${i}`,
        method: 'tools/call',
        params: { name: 'click', arguments: { uid: `flood-${i}` } },
      });
    }
    wrapper.sendBatch(floodBatch);
    // tools/list bypasses the proxy queue and answers straight from the
    // catalog, so its response proves stdin ingested every flood line above.
    await wrapper.requestOnce('flood-sentinel', 'tools/list', {});

    // Stop consuming stdout without closing it: closing the read end would
    // surface EPIPE and turn this into the stdout-failure cancel flavor before
    // the upstream-exit trigger fires. A blocked-but-open pipe wedges the
    // active protocolOutput write so the queued backlog can never fall under
    // the drain floor during the pass.
    wrapper.child.stdout.removeAllListeners('data');
    wrapper.child.stdout.pause();

    triggerUpstreamExit(fixture, 7);
    // Hold the deferred begin until the abandonment is observed: releasing
    // earlier unblocks the proxy chain, whose continuations would self-settle
    // the remaining queued work inside the pass's yield gaps and erase the
    // abandonment accounting this test pins. Releasing after the abandonment
    // lets the blocked active op settle so cleanup can proceed.
    await waitUntil(
      () => wrapper.stderrText().includes('protocol stdout stopped draining'),
      () => `shutdown pass never abandoned a stopped peer; stderr: ${wrapper.stderrText().slice(-1000)}`,
      10_000,
    );
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(20_000);
    assert.equal(
      outcome.code,
      1,
      `a peer that stopped draining must force exit 1 via the bounded shutdown flush; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i,
    );
    assert.match(
      wrapper.stderrText(),
      /protocol stdout stopped draining during shutdown rejection pass/,
      'a paused peer must be abandoned via the drain quiet window, not via the backlog cap',
    );
    assert.doesNotMatch(
      wrapper.stderrText(),
      /queued backlog limit|protocol stdout failed/,
      'abandoning a stopped peer must preempt the backlog cap entirely',
    );

    // The flood rejections the peer actually received sit in the pipe buffer;
    // node force-closes the paused stream's fd at child exit, so the
    // observable delivered set stays empty. The abandonment count is the
    // exact witness instead: with the blocker held until abandonment, every
    // flood entry is either visited (responded at most once) or abandoned, so
    // visited = FLOOD - abandoned, and it must sit far below the full flood.
    const observedFloodResponses = wrapper.messages.filter(
      (message) => typeof message?.id === 'string' && /^flood-\d+$/.test(message.id),
    );
    assert.equal(
      new Set(observedFloodResponses.map((message) => message.id)).size,
      observedFloodResponses.length,
      'every flood id may receive at most one rejection response',
    );
    const abandonedMatch = wrapper.stderrText().match(/abandoning (\d+) queued rejection/);
    assert.ok(
      abandonedMatch,
      `abandonment stderr must state the abandoned count; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    const abandonedCount = Number(abandonedMatch[1]);
    assert.ok(
      abandonedCount > 0 && abandonedCount <= FLOOD_SIZE,
      `abandoned count must be within the flood size; got ${abandonedCount}`,
    );
    const visitedCount = FLOOD_SIZE - abandonedCount;
    assert.ok(
      visitedCount < FLOOD_SIZE / 2,
      `a paused peer must stop the pass far below the full flood; visited ${visitedCount}`,
    );
    assert.ok(
      abandonedCount >= FLOOD_SIZE - 4_000,
      `a stopped peer must abandon most of the flood; got ${abandonedCount}`,
    );

    // The single-pass discriminator: shutdown-pass-started logs once per
    // shutdown body execution, ahead of the barrier guard's fast path. A
    // regression that lets the protocol-output failure re-enter shutdown
    // concurrently logs a second pass-started line here.
    const stderrLines = wrapper.stderrText().split(/\r?\n/);
    const passStartedLines = stderrLines.filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `shutdown body must run exactly one pass under protocol output failure; got ${passStartedLines.length} shutdown-pass-started lines: ${passStartedLines.join(' | ')}`,
    );
    const rejectedLines = stderrLines.filter((line) =>
      line.includes('"phase":"queued-work-rejected"')
    );
    assert.equal(
      rejectedLines.length,
      1,
      `queued-work-rejected must also fire exactly once; got ${rejectedLines.length}: ${rejectedLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('queued rejection flood fully delivers every rejection once on a draining stdout peer', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'flood-drain-shutdown-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('flood-drain-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'flood-drain-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `flood blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // Unlike the paused-peer flood above, stdout keeps being consumed here, so
    // the periodic yield in the rejection pass must let the protocol write
    // chain drain each batch: every queued request is rejected exactly once
    // without ever tripping the 1MB queued backlog cap.
    const FLOOD_SIZE = 12_000;
    const floodBatch = [];
    for (let i = 0; i < FLOOD_SIZE; i += 1) {
      floodBatch.push({
        jsonrpc: '2.0',
        id: `flood-${i}`,
        method: 'tools/call',
        params: { name: 'click', arguments: { uid: `flood-${i}` } },
      });
    }
    wrapper.sendBatch(floodBatch);
    await wrapper.requestOnce('flood-sentinel', 'tools/list', {});

    triggerUpstreamExit(fixture, 7);
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"shutdown-pass-started"'),
      () => `shutdown pass did not start; stderr: ${wrapper.stderrText().slice(-1000)}`,
      5_000,
    );
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(20_000);
    assert.equal(
      outcome.code,
      7,
      `child-exit shutdown without a protocol failure must exit 7; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i,
    );
    assert.doesNotMatch(
      wrapper.stderrText(),
      /queued backlog limit|protocol stdout failed/,
      'a draining peer must never trip the queued backlog cap during the rejection pass',
    );

    const rejectionsById = new Map();
    for (const message of wrapper.messages) {
      if (typeof message?.id === 'string' && /^flood-\d+$/.test(message.id)) {
        rejectionsById.set(message.id, (rejectionsById.get(message.id) ?? 0) + 1);
      }
    }
    assert.equal(rejectionsById.size, FLOOD_SIZE, 'every flood id must receive a rejection');
    for (let i = 0; i < FLOOD_SIZE; i += 1) {
      const responses = wrapper.responsesFor(`flood-${i}`);
      assert.equal(
        responses.length,
        1,
        `flood id flood-${i} must be rejected exactly once; got ${responses.length}`,
      );
      assert.deepEqual(responses[0].error, { code: -32000, message: SHUTTING_DOWN_ERROR });
    }

    assertCleanNdjsonStdout(wrapper);
    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `shutdown body must run exactly one pass on a draining peer; got ${passStartedLines.length}: ${passStartedLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('stdin-end cancel shutdown abandons active and queued managed requests with zero responses', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'cancel-shutdown-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('cancel-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'cancel-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `cancel blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    wrapper.sendBatch([
      { jsonrpc: '2.0', id: 0, method: 'tools/call', params: { name: 'click', arguments: { uid: 'cancel-zero' } } },
      { jsonrpc: '2.0', id: 'cancel-str', method: 'tools/call', params: { name: 'click', arguments: { uid: 'cancel-str' } } },
      { jsonrpc: '2.0', id: 'cancel-queued-2', method: 'tools/call', params: { name: 'click', arguments: { uid: 'cancel-two' } } },
    ]);
    await sleep(100);
    assert.equal(
      host.state.deferredBegins.length,
      1,
      'proxy queue must still be blocked behind the active operation before shutdown',
    );

    // Ending stdin is the platform-portable cancel flavor (works on win32 and
    // POSIX alike, unlike SIGTERM): a caller disconnect abandons every accepted
    // request, so cancelled queued ids must be skipped by the rejection pass
    // and never receive any response.
    wrapper.child.stdin.end();
    await sleep(200);
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(10_000);
    assert.equal(
      outcome.code,
      0,
      `stdin-end cancel shutdown must exit 0; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);

    for (const id of ['cancel-blocker', 0, 'cancel-str', 'cancel-queued-2']) {
      assert.equal(
        wrapper.responsesFor(id).length,
        0,
        `cancelled id ${String(id)} must be abandoned without any response`,
      );
    }
    assertCleanNdjsonStdout(wrapper);

    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `cancel shutdown must run exactly one pass; got ${passStartedLines.length}: ${passStartedLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('sub-cap paused flood exits 1 instead of hanging on the unbounded final flush', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'sub-cap-flood-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('sub-cap-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'sub-cap-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `sub-cap blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // ~4000 queued rejections (~540KB) stay under protocolOutput's 1MB cap for
    // the whole pass, so no backlog failure ever fires. With a paused peer the
    // drain-paced pass gives up via the quiet window and the bounded final
    // flush must then force exit 1 within the close budget; an unbounded flush
    // would hang here forever on the wedged active write (the round-4 hang).
    const FLOOD_SIZE = 4_000;
    const floodBatch = [];
    for (let i = 0; i < FLOOD_SIZE; i += 1) {
      floodBatch.push({
        jsonrpc: '2.0',
        id: `subcap-${i}`,
        method: 'tools/call',
        params: { name: 'click', arguments: { uid: `subcap-${i}` } },
      });
    }
    wrapper.sendBatch(floodBatch);
    await wrapper.requestOnce('subcap-sentinel', 'tools/list', {});

    wrapper.child.stdout.removeAllListeners('data');
    wrapper.child.stdout.pause();

    triggerUpstreamExit(fixture, 7);
    // Hold the deferred begin until the abandonment is observed, for the same
    // reason as the over-cap flood test: an early release lets the proxy chain
    // self-settle the remaining queued work and erase the abandonment path.
    await waitUntil(
      () => wrapper.stderrText().includes('protocol stdout stopped draining'),
      () => `shutdown pass never abandoned a stopped peer; stderr: ${wrapper.stderrText().slice(-1000)}`,
      10_000,
    );
    host.releaseDeferredBegins();

    // The waitForClose timeout IS the hang detector for this test.
    const outcome = await wrapper.waitForClose(20_000);
    assert.equal(
      outcome.code,
      1,
      `a paused peer must exit 1 via the bounded shutdown flush, never hang; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i,
    );
    assert.match(
      wrapper.stderrText(),
      /protocol stdout stopped draining during shutdown rejection pass/,
    );
    assertCleanNdjsonUpToPause(wrapper);

    const stderrLines = wrapper.stderrText().split(/\r?\n/);
    const passStartedLines = stderrLines.filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `sub-cap shutdown must run exactly one pass; got ${passStartedLines.length}: ${passStartedLines.join(' | ')}`,
    );
    const rejectedLines = stderrLines.filter((line) =>
      line.includes('"phase":"queued-work-rejected"')
    );
    assert.equal(
      rejectedLines.length,
      1,
      `queued-work-rejected must fire exactly once; got ${rejectedLines.length}: ${rejectedLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('first-batch protocol failure during shutdown runs exactly one pass via the pre-published barrier', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'first-batch-failure-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('cap-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'cap-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `cap blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // Two queued shutdown rejections behind the blocker, constructed so the
    // first batch trips the 1MB queued-backlog cap SYNCHRONOUSLY regardless of
    // timing or OS pipe-buffer size. The first rejection is bigger than any
    // pipe buffer, so while the peer is paused its write stays pending as the
    // active chunk; the second rejection is larger than the 1MB cap by itself,
    // so enqueueing it behind that pending write exceeds `maxPendingBytes`
    // even with zero other queued bytes. onError then re-enters
    // gracefulShutdown before the shutdown body's first await; the barrier
    // published before the pass must absorb that re-entry: exactly one
    // shutdown-pass-started line.
    const primerId = `cap-primer-${'p'.repeat(250_000)}`;
    const bigId = `cap-trip-${'q'.repeat(1_200_000)}`;
    wrapper.sendBatch([
      { jsonrpc: '2.0', id: primerId, method: 'tools/call', params: { name: 'click', arguments: { uid: 'cap-primer' } } },
      { jsonrpc: '2.0', id: bigId, method: 'tools/call', params: { name: 'click', arguments: { uid: 'cap-big' } } },
    ]);
    // tools/list bypasses the proxy queue and answers straight from the
    // catalog while stdout is still draining, so its response proves both
    // huge rejection lines were parsed and queued before the peer pauses.
    const sentinel = await wrapper.requestOnce('cap-sentinel', 'tools/list', {});
    assert.ok(sentinel.result, `cap sentinel failed: ${JSON.stringify(sentinel.error)}`);

    wrapper.child.stdout.removeAllListeners('data');
    wrapper.child.stdout.pause();

    triggerUpstreamExit(fixture, 7);
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"shutdown-pass-started"'),
      () => `shutdown pass did not start; stderr: ${wrapper.stderrText().slice(-1000)}`,
      5_000,
    );
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(20_000);
    assert.equal(
      outcome.code,
      1,
      `a first-batch protocol failure must exit 1; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i,
    );
    assert.match(
      wrapper.stderrText(),
      /queued backlog limit/,
      'the first big rejection must trip the queued backlog cap while parked under it',
    );
    assertCleanNdjsonUpToPause(wrapper);

    const stderrLines = wrapper.stderrText().split(/\r?\n/);
    const passStartedLines = stderrLines.filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `a synchronous first-batch protocol failure must be absorbed by the barrier and run exactly one pass; got ${passStartedLines.length}: ${passStartedLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('slow-draining peer receives every queued rejection exactly once and exits cleanly', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let slowPeer = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'slow-drain-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('slow-drain-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'slow-drain-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `slow-drain blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    // ~7000 queued rejections (~950KB, under the 1MB cap). The peer drains
    // slowly but steadily (16KB per 5ms in a dedicated reader process), so the
    // progress-based drain wait must keep yielding until the whole backlog is
    // below the floor: every rejection is delivered exactly once and the
    // wrapper keeps its child-exit code 7. Removing the final flush or the
    // progress check loses rejections here.
    const FLOOD_SIZE = 7_000;
    const floodBatch = [];
    for (let i = 0; i < FLOOD_SIZE; i += 1) {
      floodBatch.push({
        jsonrpc: '2.0',
        id: `slow-${i}`,
        method: 'tools/call',
        params: { name: 'click', arguments: { uid: `slow-${i}` } },
      });
    }
    wrapper.sendBatch(floodBatch);
    await wrapper.requestOnce('slow-sentinel', 'tools/list', {});

    slowPeer = startSlowPeerReader(wrapper);

    triggerUpstreamExit(fixture, 7);
    // Hold the deferred begin until the rejection pass has fully completed:
    // the pass must deliver all 7000 rejections itself through the paced drain
    // wait, and releasing earlier would let the proxy chain self-settle the
    // remaining queued work instead of pinning the pass's pacing behavior.
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"queued-work-rejected"'),
      () => `shutdown pass never finished rejecting queued work; stderr: ${wrapper.stderrText().slice(-1000)}`,
      15_000,
    );
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(30_000);
    assert.equal(
      outcome.code,
      7,
      `a steadily draining peer must keep exit code 7; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i,
    );
    assert.doesNotMatch(
      wrapper.stderrText(),
      /stopped draining during shutdown rejection pass|queued backlog limit|protocol stdout failed/,
      'a steadily draining peer must never be abandoned and never trip the backlog cap',
    );

    // Let the slow peer finish receiving whatever the wrapper flushed before
    // exit, then parse its byte stream exactly once per flood id.
    await waitUntil(
      () => slowPeer.chunks.length > 0 && wrapper.closeInfo() !== null,
      'slow peer produced no bytes',
      5_000,
    );
    await Promise.race([slowPeer.closed, sleep(2_000)]);
    slowPeer.stop();

    const deliveredText = Buffer.concat(slowPeer.chunks.map((chunk) => Buffer.from(chunk))).toString('utf8');
    const deliveredLines = deliveredText.split('\n');
    const trailingPartial = deliveredLines.pop();
    assert.equal(
      trailingPartial,
      '',
      `slow peer received a partial trailing line (${trailingPartial?.length} bytes): the final flush must deliver whole lines`,
    );
    const deliveredIds = new Map();
    for (const line of deliveredLines) {
      if (!line) continue;
      const message = JSON.parse(line);
      if (typeof message?.id === 'string' && /^slow-\d+$/.test(message.id)) {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
      }
    }
    assert.equal(deliveredIds.size, FLOOD_SIZE, 'every slow-flood id must receive a rejection');
    for (let i = 0; i < FLOOD_SIZE; i += 1) {
      assert.equal(
        deliveredIds.get(`slow-${i}`),
        1,
        `slow-flood id slow-${i} must be delivered exactly once`,
      );
    }

    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `slow-drain shutdown must run exactly one pass; got ${passStartedLines.length}: ${passStartedLines.join(' | ')}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      slowPeer?.stop();
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('long-id rejection batch stays under the pending byte budget on a draining peer', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let slowPeer = null;
  let bodyError = null;

  // Every rejection response here is individually valid, but 256 of them with
  // long string ids cross the queue's 1MB pending byte budget inside the
  // first synchronous stretch (before the first 256-request yield). Pacing
  // must count serialized bytes, not only requests, or the queue records a
  // permanent failure that silently loses the rest of the batch even though
  // this peer keeps draining.
  const LONG_ID_PATTERN = /^long-\d{4}x{4200}$/;
  const BATCH_SIZE = 300;
  const longId = (i) => `long-${String(i).padStart(4, '0')}${'x'.repeat(4200)}`;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'long-id-drain-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('blocker-long-id', 'tools/call', {
      name: 'click',
      arguments: { uid: 'blocker-long-id' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    const batch = [];
    for (let i = 0; i < BATCH_SIZE; i += 1) {
      batch.push({
        jsonrpc: '2.0',
        id: longId(i),
        method: 'tools/call',
        params: { name: 'click', arguments: { uid: `long-${i}` } },
      });
    }
    wrapper.sendBatch(batch);
    await wrapper.requestOnce('long-id-sentinel', 'tools/list', {});

    slowPeer = startSlowPeerReader(wrapper);

    triggerUpstreamExit(fixture, 7);
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"queued-work-rejected"'),
      () => `shutdown pass never finished rejecting queued work; stderr: ${wrapper.stderrText().slice(-1000)}`,
      30_000,
    );
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(30_000);
    assert.equal(
      outcome.code,
      7,
      `a draining peer must keep exit code 7 even when long ids inflate the batch; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /queued backlog limit|protocol stdout failed|stopped draining during shutdown rejection pass/,
      'individually valid rejections must never trip the byte budget while the peer keeps draining',
    );

    // Let the slow peer finish receiving whatever the wrapper flushed before
    // exit, then parse its byte stream exactly once per long id.
    await waitUntil(
      () => slowPeer.chunks.length > 0 && wrapper.closeInfo() !== null,
      'slow peer produced no bytes',
      5_000,
    );
    await Promise.race([slowPeer.closed, sleep(2_000)]);
    slowPeer.stop();

    const deliveredText = Buffer.concat(slowPeer.chunks.map((chunk) => Buffer.from(chunk))).toString('utf8');
    const deliveredLines = deliveredText.split('\n');
    const trailingPartial = deliveredLines.pop();
    assert.equal(
      trailingPartial,
      '',
      `slow peer received a partial trailing line (${trailingPartial?.length} bytes): the final flush must deliver whole lines`,
    );
    const deliveredIds = new Map();
    for (const line of deliveredLines) {
      if (!line) continue;
      const message = JSON.parse(line);
      if (typeof message?.id === 'string' && LONG_ID_PATTERN.test(message.id)) {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
        assert.deepEqual(
          message.error,
          { code: -32000, message: SHUTTING_DOWN_ERROR },
          `rejection for ${message.id.slice(0, 24)}... must carry the shutdown error`,
        );
      }
    }
    assert.equal(
      deliveredIds.size,
      BATCH_SIZE,
      `every long-id request must receive its rejection; got ${deliveredIds.size}/${BATCH_SIZE}`,
    );
    for (const [id, count] of deliveredIds) {
      assert.equal(count, 1, `long id ${id.slice(0, 24)}... must be delivered exactly once`);
    }

    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `long-id drain shutdown must run exactly one pass; got ${passStartedLines.length}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      slowPeer?.stop();
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('mixed-size rejection batch delivers every reply once when an active write delays the drain yield', async () => {
  // Pacing against the remaining byte budget before waiting is not enough on
  // its own: the budget check runs before the wait, and the bounded drain only
  // pulls the queued backlog under one pipe high-water mark. That floor does
  // not guarantee room for the *next* reply: a near-cap reply fits an empty
  // queue yet exceeds the space left below the floor, and one event-loop
  // yield can finish before an active write callback frees anything (queued
  // bytes only move when a queued write becomes active, and an active write
  // larger than the pipe cannot flush within one yield because the draining
  // peer paces its reads). The pass must therefore wait for the space the
  // specific serialized reply needs and recheck before enqueueing; otherwise
  // the unconditional enqueue trips the queue's permanent-failure condition
  // and silently loses the rest of the batch on a peer that keeps draining.
  //
  // The drain wait must also observe progress WITHIN the active frame, not
  // only in the queued backlog: a near-cap first reply becomes the active
  // write, and queuedBytes stays pinned behind it until its callback fires
  // (roughly a pipe high-water mark per peer read, hundreds of milliseconds)
  // even though the peer keeps reading steadily the whole time. A wait that
  // only watches queuedBytes would call that peer stalled after one quiet
  // window and abandon the third reply. The remaining-byte counter must drop
  // as chunks of the active frame are accepted, so a steadily draining peer
  // survives the wait while a fully stopped one still times out.
  const QUEUE_CAP_BYTES = 1024 * 1024;
  // Mirrors the wrapper's serializedRejectionLineBytes for the same payload
  // shape and key order, so every size below is the exact on-wire byte count.
  const rejectionLineBytes = (id) => Buffer.byteLength(JSON.stringify(
    { jsonrpc: '2.0', id, error: { code: -32000, message: SHUTTING_DOWN_ERROR } },
  )) + 1;
  const padId = (prefix, targetBytes) => {
    assert.ok(
      rejectionLineBytes(prefix) < targetBytes,
      `${prefix} base rejection line must be smaller than its ${targetBytes}-byte target`,
    );
    const id = `${prefix}${'p'.repeat(targetBytes - rejectionLineBytes(prefix))}`;
    assert.equal(
      rejectionLineBytes(id),
      targetBytes,
      `${prefix} rejection line must serialize to exactly ${targetBytes} bytes`,
    );
    return id;
  };
  // First reply: becomes the queue's ACTIVE write near the whole budget. Its
  // callback cannot complete until the slow steady peer has drained the whole
  // frame (hundreds of milliseconds), and partial reads of that frame do not
  // move queuedBytes at all: a wait that only watches the queued backlog
  // would call this peer stalled after one quiet window despite continuous
  // reads.
  const wideId = padId('wide-0001', 1_048_000);
  // Second reply: sits QUEUED (~50KB) behind the active write, frozen in the
  // byte counter until the active write completes.
  const midId = padId('mid-0001', 50_000);
  // Third reply: fits an empty queue but not the queue while the mid reply is
  // still queued: it needs queuedBytes to drop below
  // QUEUE_CAP_BYTES - rejectionLineBytes(hugeId) (~576 bytes), which happens
  // only when the mid reply becomes the active write after the wide frame
  // finishes. This is the reply a queued-bytes-only wait loses.
  const hugeId = padId('huge-0001', 1_048_000);
  const tailIds = ['tail-0001', 'tail-0002'];
  const expectedIds = [wideId, midId, hugeId, ...tailIds];
  const batch = [wideId, midId, hugeId, ...tailIds].map((id) => ({
    jsonrpc: '2.0',
    id,
    method: 'tools/call',
    params: { name: 'click', arguments: { uid: `mixed-${id.slice(0, 9)}` } },
  }));
  // Size-model preconditions for the race this test pins: the wide and huge
  // replies fit the cap only in an empty queue, and the queued mid reply
  // pushes the huge pre-check over the cap while the huge reply still fits
  // individually.
  assert.ok(
    rejectionLineBytes(wideId) <= QUEUE_CAP_BYTES,
    'the wide reply must fit an empty queue individually',
  );
  assert.ok(
    rejectionLineBytes(hugeId) <= QUEUE_CAP_BYTES,
    'the huge reply must fit an empty queue individually',
  );
  assert.ok(
    rejectionLineBytes(midId) + rejectionLineBytes(hugeId) > QUEUE_CAP_BYTES,
    'the queued mid reply plus the huge reply must exceed the cap before any drain',
  );
  assert.ok(
    rejectionLineBytes(midId) > QUEUE_CAP_BYTES - rejectionLineBytes(hugeId),
    'the mid reply alone must occupy more than the space the huge reply leaves below the cap',
  );

  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let slowPeer = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'mixed-size-drain-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('mixed-blocker', 'tools/call', {
      name: 'click',
      arguments: { uid: 'mixed-blocker' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    wrapper.sendBatch(batch);
    await wrapper.requestOnce('mixed-sentinel', 'tools/list', {});

    slowPeer = startSlowPeerReader(wrapper);

    triggerUpstreamExit(fixture, 7);
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"queued-work-rejected"'),
      () => `shutdown pass never finished rejecting queued work; stderr: ${wrapper.stderrText().slice(-1000)}`,
      30_000,
    );
    host.releaseDeferredBegins();

    const outcome = await wrapper.waitForClose(30_000);
    assert.equal(
      outcome.code,
      7,
      `a draining peer must keep exit code 7 for a mixed-size batch; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /queued backlog limit|protocol stdout failed|stopped draining during shutdown rejection pass/,
      'individually valid mixed-size rejections must never trip the byte budget while the peer keeps draining',
    );

    // Let the slow peer finish receiving whatever the wrapper flushed before
    // exit, then parse its byte stream exactly once per expected id.
    await waitUntil(
      () => slowPeer.chunks.length > 0 && wrapper.closeInfo() !== null,
      'slow peer produced no bytes',
      5_000,
    );
    await Promise.race([slowPeer.closed, sleep(2_000)]);
    slowPeer.stop();

    const deliveredText = Buffer.concat(slowPeer.chunks.map((chunk) => Buffer.from(chunk))).toString('utf8');
    const deliveredLines = deliveredText.split('\n');
    const trailingPartial = deliveredLines.pop();
    assert.equal(
      trailingPartial,
      '',
      `slow peer received a partial trailing line (${trailingPartial?.length} bytes): the final flush must deliver whole lines`,
    );
    const deliveredIds = new Map();
    for (const line of deliveredLines) {
      if (!line) continue;
      const message = JSON.parse(line);
      if (typeof message?.id === 'string' && expectedIds.includes(message.id)) {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
        assert.deepEqual(
          message.error,
          { code: -32000, message: SHUTTING_DOWN_ERROR },
          `rejection for ${message.id.slice(0, 24)}... must carry the shutdown error`,
        );
      }
    }
    assert.equal(
      deliveredIds.size,
      expectedIds.length,
      `every mixed-size request id must receive its rejection; got ${deliveredIds.size}/${expectedIds.length}`,
    );
    for (const [id, count] of deliveredIds) {
      assert.equal(count, 1, `id ${id.slice(0, 24)}... must be delivered exactly once`);
    }

    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `mixed-size drain shutdown must run exactly one pass; got ${passStartedLines.length}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      slowPeer?.stop();
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('deferred operation completing while the rejection queue is full waits for capacity and keeps the exit code', async () => {
  // The rejection pass can finish scheduling while an active write and a
  // nearly full pending queue still exist. A managed operation completing at
  // that moment (its begin barrier settles while the paced batch is still
  // draining) must share the pass's capacity accounting: an unconditional
  // write that does not fit the remaining budget trips the queue's
  // permanent-failure condition, which skips every paced rejection already
  // scheduled, fails the final flush, and forces exit 1 even though the peer
  // keeps draining. The completion write must instead wait for the space its
  // specific line needs (bounded by the same progress-aware quiet window) and
  // the flavor's exit code must survive.
  const QUEUE_CAP_BYTES = 1024 * 1024;
  const rejectionLineBytes = (id) => Buffer.byteLength(JSON.stringify(
    { jsonrpc: '2.0', id, error: { code: -32000, message: SHUTTING_DOWN_ERROR } },
  )) + 1;
  const padId = (prefix, targetBytes) => {
    assert.ok(
      rejectionLineBytes(prefix) < targetBytes,
      `${prefix} base rejection line must be smaller than its ${targetBytes}-byte target`,
    );
    const id = `${prefix}${'p'.repeat(targetBytes - rejectionLineBytes(prefix))}`;
    assert.equal(
      rejectionLineBytes(id),
      targetBytes,
      `${prefix} rejection line must serialize to exactly ${targetBytes} bytes`,
    );
    return id;
  };
  // The batch fills the queue synchronously: the wide reply becomes the slow
  // ACTIVE write (active bytes do not count against the pending budget), and
  // the mid + full replies enqueue back-to-back because each still fits the
  // remaining budget at its turn.
  const wideId = padId('wide-0001', 1_048_000);
  const midId = padId('mid-0001', 50_000);
  const fullId = padId('full-0001', 998_000);
  const batch = [wideId, midId, fullId].map((id) => ({
    jsonrpc: '2.0',
    id,
    method: 'tools/call',
    params: { name: 'click', arguments: { uid: `full-${id.slice(0, 9)}` } },
  }));
  // The deferred operation's begin settles with a host-provided failure whose
  // message dominates the response line (the cited completion write at the
  // managed-routing error path). It fits an empty queue individually but must
  // NOT fit the space left while the batch keeps the queue full.
  const BEGIN_ERROR_MESSAGE = 'E'.repeat(1_000_000);
  const completionLineBytes = Buffer.byteLength(JSON.stringify(
    { jsonrpc: '2.0', id: 'deferred-big', error: { code: -32000, message: BEGIN_ERROR_MESSAGE } },
  )) + 1;
  const queuedAfterBatch = rejectionLineBytes(midId) + rejectionLineBytes(fullId);
  assert.ok(
    queuedAfterBatch <= QUEUE_CAP_BYTES,
    'the mid and full replies must fit the cap together so the pass schedules all three synchronously',
  );
  assert.ok(
    rejectionLineBytes(wideId) <= QUEUE_CAP_BYTES,
    'the wide reply must fit an empty queue individually so it becomes the active write',
  );
  assert.ok(
    completionLineBytes > QUEUE_CAP_BYTES - queuedAfterBatch,
    'the completion line must not fit the space left while the batch keeps the queue full',
  );
  assert.ok(
    completionLineBytes <= QUEUE_CAP_BYTES,
    'the completion line must fit an empty queue individually so the paced write can deliver it',
  );

  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let slowPeer = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'deferred-completion-full-queue-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request('deferred-big', 'tools/call', {
      name: 'click',
      arguments: { uid: 'deferred-big' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `active click did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    wrapper.sendBatch(batch);
    await wrapper.requestOnce('full-sentinel', 'tools/list', {});

    slowPeer = startSlowPeerReader(wrapper);

    triggerUpstreamExit(fixture, 7);
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"queued-work-rejected"'),
      () => `shutdown pass never finished rejecting queued work; stderr: ${wrapper.stderrText().slice(-1000)}`,
      30_000,
    );
    // The pass has finished scheduling; the wide write is still active and the
    // pending queue is still full. Settle the deferred operation NOW: its
    // completion response is larger than the space left in the queue.
    host.releaseDeferredBegins({ ok: false, error: BEGIN_ERROR_MESSAGE });

    const outcome = await wrapper.waitForClose(30_000);
    assert.equal(
      outcome.code,
      7,
      `a draining peer must keep exit code 7 when a deferred operation completes into a full queue; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /queued backlog limit|protocol stdout failed|stopped draining during shutdown/,
      'the deferred completion must wait for capacity instead of tripping the queue budget',
    );

    // Let the slow peer finish receiving whatever the wrapper flushed before
    // exit, then parse its byte stream exactly once per expected id.
    await waitUntil(
      () => slowPeer.chunks.length > 0 && wrapper.closeInfo() !== null,
      'slow peer produced no bytes',
      5_000,
    );
    await Promise.race([slowPeer.closed, sleep(2_000)]);
    slowPeer.stop();

    const deliveredText = Buffer.concat(slowPeer.chunks.map((chunk) => Buffer.from(chunk))).toString('utf8');
    const deliveredLines = deliveredText.split('\n');
    const trailingPartial = deliveredLines.pop();
    assert.equal(
      trailingPartial,
      '',
      `slow peer received a partial trailing line (${trailingPartial?.length} bytes): the final flush must deliver whole lines`,
    );
    const expectedIds = [wideId, midId, fullId];
    const deliveredIds = new Map();
    for (const line of deliveredLines) {
      if (!line) continue;
      const message = JSON.parse(line);
      if (typeof message?.id === 'string' && expectedIds.includes(message.id)) {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
        assert.deepEqual(
          message.error,
          { code: -32000, message: SHUTTING_DOWN_ERROR },
          `rejection for ${message.id.slice(0, 24)}... must carry the shutdown error`,
        );
      }
      if (message?.id === 'deferred-big') {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
        assert.equal(
          message.error?.message,
          BEGIN_ERROR_MESSAGE,
          'the deferred operation completion must deliver the host begin failure verbatim',
        );
      }
    }
    assert.equal(
      deliveredIds.size,
      expectedIds.length + 1,
      `every batch id and the deferred completion must be delivered; got ${deliveredIds.size}/${expectedIds.length + 1}`,
    );
    for (const [id, count] of deliveredIds) {
      assert.equal(count, 1, `id ${String(id).slice(0, 24)} must be delivered exactly once`);
    }

    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `deferred-completion shutdown must run exactly one pass; got ${passStartedLines.length}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      slowPeer?.stop();
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('a concurrent completion entering the queue mid-wait cannot hide drain progress', async () => {
  // The drain wait must observe WRITE progress, not remaining queue bytes.
  // Its quiet timer resets only while the counter it watches moves the right
  // way; a counter that mixes queue depth with write progress can be pinned by
  // a concurrent reply that legitimately enters the queue during the wait (a
  // deferred operation completing mid-pass, or a late stdin request): the
  // freshly enqueued bytes push the remaining total back above its earlier
  // minimum, and at the paced peer's rate the extra bytes exceed what one
  // quiet window can drain, so the total never undercuts the minimum even
  // though the peer accepts chunk after chunk. The wait then "times out",
  // abandons the replies it has not visited yet, and forces exit 1 — hiding
  // real, continuous write progress. Completed bytes (chunks actually accepted
  // by the peer) move monotonically regardless of queue depth, so tracking
  // progress on them keeps the same stopped-reader bound (no accepted chunk
  // for a full quiet window still gives up) while a steadily draining peer
  // survives concurrent enqueues.
  //
  // Size model (peer: one 16KiB chunk per 5ms => 40 chunks per 200ms window):
  // the concurrent completion line spans 48 peer chunks, so no 200ms window
  // can drain enough of it to undercut the pre-enqueue minimum. The test
  // releases the deferred operation AFTER the pass started waiting (the wide
  // frame pins the wait for ~64 chunks) and BEFORE the pass finishes, which is
  // exactly the concurrent window the existing tests never exercise: they all
  // release the deferred operation after the rejection pass has completed.
  const QUEUE_CAP_BYTES = 1024 * 1024;
  const PEER_CHUNK_BYTES = 16 * 1024;
  const QUIET_WINDOW_CHUNKS = 40; // 200ms / 5ms per 16KiB chunk
  const rejectionLineBytes = (id) => Buffer.byteLength(JSON.stringify(
    { jsonrpc: '2.0', id, error: { code: -32000, message: SHUTTING_DOWN_ERROR } },
  )) + 1;
  const padId = (prefix, targetBytes) => {
    assert.ok(
      rejectionLineBytes(prefix) < targetBytes,
      `${prefix} base rejection line must be smaller than its ${targetBytes}-byte target`,
    );
    const id = `${prefix}${'p'.repeat(targetBytes - rejectionLineBytes(prefix))}`;
    assert.equal(
      rejectionLineBytes(id),
      targetBytes,
      `${prefix} rejection line must serialize to exactly ${targetBytes} bytes`,
    );
    return id;
  };
  // The batch is the mixed-size shape: the wide reply becomes the slow ACTIVE
  // write, the mid reply sits queued behind it, and the huge reply cannot fit
  // while mid is queued (mid + huge > cap), so the pass parks in the drain
  // wait until mid becomes the active write.
  const wideId = padId('wide-0001', 1_048_000);
  const midId = padId('mid-0001', 50_000);
  const hugeId = padId('huge-0001', 1_048_000);
  const tailIds = ['tail-0001', 'tail-0002'];
  // The concurrent completion reply spans 48 peer chunks: strictly more than
  // one quiet window can drain (40 chunks), so a remaining-bytes minimum
  // cannot be undercut within the window even with continuous progress.
  const CONCURRENT_ID = 'concurrent-completion';
  const CONCURRENT_LINE_TARGET = 48 * PEER_CHUNK_BYTES;
  const concurrentBaseLine = Buffer.byteLength(JSON.stringify(
    { jsonrpc: '2.0', id: CONCURRENT_ID, error: { code: -32000, message: '' } },
  )) + 1;
  const CONCURRENT_ERROR_MESSAGE = 'C'.repeat(CONCURRENT_LINE_TARGET - concurrentBaseLine);
  const completionLineBytes = Buffer.byteLength(JSON.stringify(
    { jsonrpc: '2.0', id: CONCURRENT_ID, error: { code: -32000, message: CONCURRENT_ERROR_MESSAGE } },
  )) + 1;
  assert.equal(
    completionLineBytes,
    CONCURRENT_LINE_TARGET,
    'the concurrent completion line must span exactly 48 peer chunks',
  );
  assert.ok(
    rejectionLineBytes(midId) + rejectionLineBytes(hugeId) > QUEUE_CAP_BYTES,
    'the queued mid reply plus the huge reply must exceed the cap so the pass waits for huge',
  );
  assert.ok(
    completionLineBytes > QUIET_WINDOW_CHUNKS * PEER_CHUNK_BYTES,
    'the concurrent reply must exceed what one quiet window drains at the paced peer rate',
  );
  assert.ok(
    completionLineBytes + rejectionLineBytes(midId) <= QUEUE_CAP_BYTES,
    'the concurrent reply must fit alongside the queued mid reply so it enqueues without waiting',
  );
  assert.ok(
    completionLineBytes <= QUEUE_CAP_BYTES,
    'the concurrent reply must fit an empty queue individually',
  );

  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  let wrapper = null;
  let slowPeer = null;
  let bodyError = null;

  try {
    wrapper = driveWrapper(fixture, { PINVOU3_BROWSER_LIFECYCLE_DIAGNOSTICS: '1' });
    await wrapper.requestOnce(1, 'initialize', {
      protocolVersion: '2024-11-05',
      capabilities: {},
      clientInfo: { name: 'concurrent-completion-drain-test', version: '0' },
    });
    wrapper.notify('notifications/initialized');
    const warmUp = await wrapper.requestOnce('warmup-pages', 'tools/call', {
      name: 'list_pages',
      arguments: {},
    });
    assert.equal(warmUp.error, undefined, `warmup failed: ${JSON.stringify(warmUp.error)}`);

    host.state.deferBeginOperation = true;
    wrapper.request(CONCURRENT_ID, 'tools/call', {
      name: 'click',
      arguments: { uid: 'concurrent-completion' },
    });
    await waitUntil(
      () => host.state.deferredBegins.length === 1,
      () => `concurrent blocker did not block in begin_agent_operation; stderr: ${wrapper.stderrText()}`,
      5_000,
    );

    const batch = [wideId, midId, hugeId, ...tailIds].map((id) => ({
      jsonrpc: '2.0',
      id,
      method: 'tools/call',
      params: { name: 'click', arguments: { uid: `mixed-${id.slice(0, 9)}` } },
    }));
    wrapper.sendBatch(batch);
    await wrapper.requestOnce('concurrent-sentinel', 'tools/list', {});

    slowPeer = startSlowPeerReader(wrapper);

    triggerUpstreamExit(fixture, 7);
    // Release DURING the pass's drain wait, not after it: once shutdown is
    // entered the pass has already parked waiting for room for the huge reply
    // (the wide active frame needs ~64 peer chunks), so a completion landing
    // ~50ms in enqueues its 48-chunk reply straight into that wait.
    await waitUntil(
      () => wrapper.stderrText().includes('"phase":"shutdown-entered"'),
      () => `shutdown did not start after upstream exit; stderr: ${wrapper.stderrText().slice(-1000)}`,
      5_000,
    );
    await sleep(50);
    host.releaseDeferredBegins({ ok: false, error: CONCURRENT_ERROR_MESSAGE });

    const outcome = await wrapper.waitForClose(30_000);
    assert.equal(
      outcome.code,
      7,
      `continuous drain progress must survive a concurrent enqueue and keep exit code 7; stderr tail: ${wrapper.stderrText().slice(-2000)}`,
    );
    assert.equal(outcome.signal, null);
    assert.doesNotMatch(wrapper.stderrText(), /unhandled rejection|uncaught exception|UnhandledPromiseRejection/i);
    assert.doesNotMatch(
      wrapper.stderrText(),
      /stopped draining during shutdown rejection pass|queued backlog limit|protocol stdout failed/,
      'a peer that keeps draining must never be abandoned, cap-tripped, or failed',
    );

    // Let the slow peer finish receiving whatever the wrapper flushed before
    // exit, then parse its byte stream exactly once per expected id.
    await waitUntil(
      () => slowPeer.chunks.length > 0 && wrapper.closeInfo() !== null,
      'slow peer produced no bytes',
      5_000,
    );
    await Promise.race([slowPeer.closed, sleep(2_000)]);
    slowPeer.stop();

    const deliveredText = Buffer.concat(slowPeer.chunks.map((chunk) => Buffer.from(chunk))).toString('utf8');
    const deliveredLines = deliveredText.split('\n');
    const trailingPartial = deliveredLines.pop();
    assert.equal(
      trailingPartial,
      '',
      `slow peer received a partial trailing line (${trailingPartial?.length} bytes): the final flush must deliver whole lines`,
    );
    const expectedIds = [wideId, midId, hugeId, ...tailIds];
    const deliveredIds = new Map();
    for (const line of deliveredLines) {
      if (!line) continue;
      const message = JSON.parse(line);
      if (typeof message?.id === 'string' && expectedIds.includes(message.id)) {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
        assert.deepEqual(
          message.error,
          { code: -32000, message: SHUTTING_DOWN_ERROR },
          `rejection for ${message.id.slice(0, 24)}... must carry the shutdown error`,
        );
      }
      if (message?.id === CONCURRENT_ID) {
        deliveredIds.set(message.id, (deliveredIds.get(message.id) ?? 0) + 1);
        assert.equal(
          message.error?.message,
          CONCURRENT_ERROR_MESSAGE,
          'the concurrent completion must deliver the host begin failure verbatim',
        );
      }
    }
    assert.equal(
      deliveredIds.size,
      expectedIds.length + 1,
      `every batch id and the concurrent completion must be delivered in full; got ${deliveredIds.size}/${expectedIds.length + 1}`,
    );
    for (const [id, count] of deliveredIds) {
      assert.equal(count, 1, `id ${String(id).slice(0, 24)} must be delivered exactly once`);
    }

    const passStartedLines = wrapper.stderrText().split(/\r?\n/).filter((line) =>
      line.includes('"phase":"shutdown-pass-started"')
    );
    assert.equal(
      passStartedLines.length,
      1,
      `concurrent-completion shutdown must run exactly one pass; got ${passStartedLines.length}`,
    );
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    await safeCleanup(() => {
      slowPeer?.stop();
      host.releaseDeferredBegins();
      return cleanupFixture(fixture, host, wrapper);
    }, bodyError);
  }
});

test('duplicate queued ids are answered exactly once or abandoned zero times', async () => {
  // Part 1: upstream-exit (non-cancel) flavor — two queued lines sharing one
  // id must receive exactly one shutdown rejection in total.
  {
    const fixture = await makeFixture();
    const host = createFakeHost(fixture);
    let wrapper = null;
    let bodyError = null;
    try {
      wrapper = await startHostedProxy(fixture, host, 'dup-id-exit-test');
      host.state.deferBeginOperation = true;
      wrapper.request('dup-exit-blocker', 'tools/call', {
        name: 'click',
        arguments: { uid: 'dup-exit-blocker' },
      });
      await waitUntil(
        () => host.state.deferredBegins.length === 1,
        () => `dup-exit blocker did not block; stderr: ${wrapper.stderrText()}`,
        5_000,
      );
      wrapper.sendBatch([
        { jsonrpc: '2.0', id: 'dup-exit', method: 'tools/call', params: { name: 'click', arguments: { uid: 'first' } } },
        { jsonrpc: '2.0', id: 'dup-exit', method: 'tools/call', params: { name: 'click', arguments: { uid: 'second' } } },
      ]);
      await sleep(100);

      triggerUpstreamExit(fixture, 7);
      host.releaseDeferredBegins();
      const outcome = await wrapper.waitForClose(10_000);
      assert.equal(outcome.code, 7);
      assertCleanNdjsonStdout(wrapper);
      assert.equal(
        wrapper.responsesFor('dup-exit').length,
        1,
        `a duplicated queued id must be rejected exactly once; got ${wrapper.responsesFor('dup-exit').length}`,
      );
      assert.deepEqual(
        wrapper.responsesFor('dup-exit')[0].error,
        { code: -32000, message: SHUTTING_DOWN_ERROR },
      );
    } catch (error) {
      bodyError = error;
      throw error;
    } finally {
      await safeCleanup(() => {
        host.releaseDeferredBegins();
        return cleanupFixture(fixture, host, wrapper);
      }, bodyError);
    }
  }

  // Part 2: stdin-end (cancel) flavor — two queued lines sharing one id are
  // abandoned callers, so they must receive zero responses. Deleting the
  // shared id from the cancel set mid-pass would let the second duplicate
  // through as a response.
  {
    const fixture = await makeFixture();
    const host = createFakeHost(fixture);
    let wrapper = null;
    let bodyError = null;
    try {
      wrapper = await startHostedProxy(fixture, host, 'dup-id-cancel-test');
      host.state.deferBeginOperation = true;
      wrapper.request('dup-cancel-blocker', 'tools/call', {
        name: 'click',
        arguments: { uid: 'dup-cancel-blocker' },
      });
      await waitUntil(
        () => host.state.deferredBegins.length === 1,
        () => `dup-cancel blocker did not block; stderr: ${wrapper.stderrText()}`,
        5_000,
      );
      wrapper.sendBatch([
        { jsonrpc: '2.0', id: 'dup-cancel', method: 'tools/call', params: { name: 'click', arguments: { uid: 'first' } } },
        { jsonrpc: '2.0', id: 'dup-cancel', method: 'tools/call', params: { name: 'click', arguments: { uid: 'second' } } },
      ]);
      await sleep(100);

      wrapper.child.stdin.end();
      await sleep(200);
      host.releaseDeferredBegins();
      const outcome = await wrapper.waitForClose(10_000);
      assert.equal(outcome.code, 0);
      assertCleanNdjsonStdout(wrapper);
      assert.equal(
        wrapper.responsesFor('dup-cancel').length,
        0,
        `cancelled duplicate ids must be abandoned without any response; got ${wrapper.responsesFor('dup-cancel').length}`,
      );
    } catch (error) {
      bodyError = error;
      throw error;
    } finally {
      await safeCleanup(() => {
        host.releaseDeferredBegins();
        return cleanupFixture(fixture, host, wrapper);
      }, bodyError);
    }
  }
});

test('fixture cleanup kills the wrapper child even when startup fails before the handle is assigned', async () => {
  const fixture = await makeFixture();
  const host = createFakeHost(fixture);
  const startedAt = Date.now();
  let orphan;
  let bodyError = null;

  try {
    // Point the CDP port at a closed endpoint so the hosted startup path fails
    // fast: the fake host answers `prepare`, but the CDP probe cannot connect.
    await new Promise((resolve) => { fixture.cdp.close(resolve); });
    atomicWriteJson(fixture.portPath, { port: 1, owner: 'app' });

    let startupError = null;
    try {
      // startHostedProxy throws on the warmup assertion; the caller's wrapper
      // handle is never assigned. driveWrapper must already have registered
      // the child on the fixture so cleanup can still reach it.
      await startHostedProxy(fixture, host, 'orphan-startup-test');
    } catch (error) {
      startupError = error;
    }
    assert.ok(startupError, 'startup against a dead CDP endpoint must fail the hosted warmup');
    orphan = fixture.wrapperChild;
    assert.ok(orphan, 'driveWrapper must register the child on the fixture immediately after spawn');
    assert.equal(orphan.exitCode, null, 'failed startup leaves the wrapper process alive');
    assert.equal(orphan.signalCode, null, 'failed startup leaves the wrapper process alive');
  } catch (error) {
    bodyError = error;
    throw error;
  } finally {
    // Cleanup runs with NO wrapper handle: only the fixture registration can
    // stop the orphan. safeCleanup preserves the original test failure here;
    // with a clean body a broken fixture still fails the test.
    await safeCleanup(() => cleanupFixture(fixture, host), bodyError);
  }
  assert.equal(
    orphan.signalCode,
    'SIGKILL',
    `fixture cleanup must SIGKILL the orphaned wrapper child; got exit ${orphan.exitCode}/${orphan.signalCode}`,
  );
  assert.ok(
    Date.now() - startedAt < 3_000,
    `orphan cleanup must stay fast; took ${Date.now() - startedAt}ms`,
  );
});
