import { readFileSync, unlinkSync, mkdirSync, watch, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { readFile, readdir, writeFile, rename, unlink } from 'node:fs/promises';
import { join } from 'node:path';
import { Worker, MessageChannel, isMainThread, workerData } from 'node:worker_threads';
import { createServer } from './http-fixture.mjs';
import { fixtureScope } from './fixture-scope.mjs';

// Test-only opt-in diagnostics. Disabled callers do not read a clock or emit.
const hostControlDiagnosticPhases = new Set(["model_close_enter", "model_timers_cleared", "model_watch_close_enter", "model_watch_close_done", "model_pending_poll_enter", "model_pending_poll_done", "model_close_awaits_done", "main_shutdown_rpc_enter", "main_shutdown_rpc_ack", "main_shutdown_ack_sent", "main_exit_wait_enter", "main_exit_wait_done", "main_terminate_enter", "main_terminate_done", "main_release_finally", "main_worker_exit", "main_stop_polling_enter", "main_stop_polling_ack", "worker_stop_poller_enter", "worker_stop_poller_done", "worker_server_close_enter", "worker_server_close_done", "worker_shutdown_reply", "worker_ack_received", "worker_configure_barrier_enter", "worker_configure_barrier_done", "worker_message_configure", "worker_message_stop_polling", "worker_message_shutdown", "worker_execute_configure", "worker_execute_stop_polling", "worker_execute_shutdown", "main_timeout_configure", "main_timeout_stop_polling", "main_timeout_shutdown"]);
let hostControlDiagnosticStarted;
let hostControlDiagnosticSequence = 0;
function hostControlPhaseDiagnostic(enabled, phase, exited) {
  if (enabled !== true) return;
  if (!hostControlDiagnosticPhases.has(phase)) return;
  try {
    hostControlDiagnosticStarted ??= performance.now();
    const frame = { phase, elapsed_ms: Math.round(performance.now() - hostControlDiagnosticStarted), seq: ++hostControlDiagnosticSequence };
    if (typeof exited === 'boolean') frame.exited = exited;
    console.error('[host-control-phase]', JSON.stringify(frame));
  } catch { /* diagnostics never replace primary failure or owned cleanup */ }
}

// The product's host-refresh deadline is not overridable from tests. Derive it
// from browser-wrapper.mjs itself instead of hard-coding a copy: a fixture-local
// literal can only ever be asserted against itself, so shrinking the product
// refresh budget would stay green.
const WRAPPER_SOURCE = readFileSync(fileURLToPath(new URL(
  '../../src-tauri/resources/common/bundle/mcp-servers/browser-wrapper.mjs',
  import.meta.url,
)), 'utf8');
function productTrustedInputRefreshTimeoutMs() {
  const windowMs = Number(
    WRAPPER_SOURCE.match(/const WINDOWS_TRUSTED_INPUT_WINDOW_MS = (\d+);/)?.[1],
  );
  const heartbeatMs = Number(
    WRAPPER_SOURCE.match(/const WINDOWS_TRUSTED_INPUT_HEARTBEAT_INTERVAL_MS = (\d+);/)?.[1],
  );
  const reserveMs = Number(
    WRAPPER_SOURCE.match(/WINDOWS_TRUSTED_INPUT_HEARTBEAT_INTERVAL_MS - (\d+);/)?.[1],
  );
  if (![windowMs, heartbeatMs, reserveMs].every(Number.isSafeInteger)) {
    throw new Error('browser host fixture could not derive the product trusted-input refresh deadline from browser-wrapper.mjs');
  }
  return windowMs - heartbeatMs - reserveMs;
}
// fs.watch notifications are hints only, so the fallback poll must leave many
// attempts inside one deadline window: a lost or coalesced Windows event must
// not cost more than a small fraction of it. Pin the relationship instead of
// asserting it in a comment, and fail loudly if it is ever broken.
export const HOST_REFRESH_DEADLINE_MS = productTrustedInputRefreshTimeoutMs();
export const HOST_POLL_INTERVAL_MS = 5;
if (HOST_POLL_INTERVAL_MS * 8 > HOST_REFRESH_DEADLINE_MS) {
  throw new Error('browser host fixture poll interval leaves no headroom inside the product host-refresh deadline');
}

const progressPhases = ['starting', 'idle', 'scan', 'read', 'write', 'control', 'cdp', 'failed', 'exists', 'directory', 'audit', 'native-readdir'];
const inputReplySlot = 3;
let workerProgress;
async function waitForBarrier(shared) {
  if (!shared) return;
  const barrier = new Int32Array(shared);
  while (Atomics.load(barrier, 0) === 1) await Atomics.waitAsync(barrier, 0, 1).value;
}
function progress(phase) {
  if (!workerProgress) return;
  Atomics.store(workerProgress, 0, progressPhases.indexOf(phase));
  Atomics.store(workerProgress, 1, Math.trunc(performance.now()));
  Atomics.add(workerProgress, 2, 1);
}

export const WINDOWS_RENAME_RETRY_DELAYS_MS = [7, 13, 23, 37];
const transientRenameCodes = new Set(['EACCES', 'EBUSY', 'EPERM']);
let atomicWriteSequence = 0;

export async function atomicWriteJson(path, value, {
  renameImpl = rename,
  platform = process.platform,
  sleepImpl = delayMs => new Promise(resolve => { setTimeout(resolve, delayMs); }),
} = {}) {
  progress('write');
  const temporary = `${path}.${process.pid}.${++atomicWriteSequence}.tmp`;
  await writeFile(temporary, JSON.stringify(value));
  for (let attempt = 0; ; attempt += 1) {
    try {
      await renameImpl(temporary, path);
      return;
    } catch (error) {
      const retryDelay = WINDOWS_RENAME_RETRY_DELAYS_MS[attempt];
      const transientWindowsLock = platform === 'win32' && transientRenameCodes.has(error?.code);
      if (!transientWindowsLock || retryDelay == null) {
        try { await unlink(temporary); } catch { /* best-effort temp cleanup */ }
        throw error;
      }
      await sleepImpl(retryDelay);
    }
  }
}

const LEASE_HEX_PATTERN = /^[0-9a-f]{32}$/;
const TAB_TOKEN_HEX_PATTERN = /^[0-9a-f]{16}$/;

function parseLeaseFields(request, mutation = false) {
  const context = mutation ? 'mutation lease' : 'lease';
  const tokenField = mutation ? 'authorization_tab_token' : 'tab_token';
  if (typeof request?.[tokenField] !== 'string') {
    return { error: `Browser host ${context} is missing ${tokenField}` };
  }
  if (typeof request.target_id !== 'string') {
    return { error: `Browser host ${context} is missing target_id` };
  }
  if (request.revision === undefined || request.revision === null) {
    return { error: `Browser host ${context} is missing revision` };
  }
  if (typeof request.lease !== 'string') {
    return { error: `Browser host ${context} is missing capability token` };
  }
  const value = {
    sessionId: request.session_id,
    tabToken: request[tokenField],
    targetId: request.target_id,
    revision: request.revision,
    lease: request.lease,
  };
  if (typeof value.sessionId !== 'string' || !value.sessionId
    || !TAB_TOKEN_HEX_PATTERN.test(value.tabToken)
    || !value.targetId || value.targetId.length > 512
    || !Number.isSafeInteger(value.revision) || value.revision < 0
    || !LEASE_HEX_PATTERN.test(value.lease)) {
    return { error: 'Browser host lease payload is invalid' };
  }
  return { value };
}

function sameLease(a, b) {
  return Boolean(a && b)
    && a.sessionId === b.sessionId
    && a.tabToken === b.tabToken
    && a.targetId === b.targetId
    && a.revision === b.revision
    && a.lease === b.lease;
}

export function createFakeHostModel(fixture, { sessionId: SESSION_ID, sessionToken: SESSION_TOKEN }, watchRequests, requestReadBarrier, phaseDiagnostics, writeOptions = {}) {
  const writeJson = (target, value) => atomicWriteJson(target, value, writeOptions);
  const requestDirectory = join(fixture.root, 'host-requests');
  mkdirSync(requestDirectory, { recursive: true });
  const handled = new Set();
  const state = {
    prepareCalls: 0,
    generation: 0,
    preparePublishesWorkspace: true,
    operationCalls: new Map(),
    operationLog: [],
    operationTimeline: [],
    consumedTombstones: [],
    operationErrors: new Map(),
    malformedOperationResponses: new Set(),
    deferredOperations: new Set(),
    // Barrier-visibility freeze: frozen operations are still handled and
    // answered normally (the wrapper lease stays healthy), but their
    // observations are withheld from operationCalls/Log/Timeline until the
    // freeze lifts, then flushed in arrival order. This models delayed
    // observation only; real IPC delay is tested separately by withholding
    // responses. Neither mode changes the wrapper's authorization deadlines.
    deferredObservations: new Set(),
    pendingObservations: [],
    currentLease: null,
    failure: null,
  };
  let leaseCounter = 0;
  const nextLeaseToken = () => (++leaseCounter).toString(16).padStart(32, '0');
  let controlState = { revision: 0, owner: 'agent', lease: null, activeOperation: null };

  const syncCurrentLease = (workspace) => {
    const tab = workspace?.tabs?.find(candidate => candidate.token === workspace.active_tab);
    state.currentLease = tab && controlState.lease ? {
      session_id: SESSION_ID,
      tab_token: tab.token,
      target_id: tab.target_id,
      revision: controlState.revision,
      lease: controlState.lease,
    } : null;
  };

  const readWorkspace = async () => {
    try { return JSON.parse(await readFile(fixture.workspacePath, 'utf8')); }
    catch (error) {
      if (['ENOENT', 'EPERM', 'EACCES', 'EBUSY'].includes(error?.code)) return null;
      throw error;
    }
  };

  const safeUnlink = async (path) => {
    try { await unlink(path); return true; }
    catch (error) {
      if (error?.code === 'ENOENT') return true;
      if (['EPERM', 'EACCES', 'EBUSY'].includes(error?.code)) return false;
      throw error;
    }
  };

  const publishWorkspace = async () => {
    const existing = await readWorkspace();
    state.generation += 1;
    const revision = Math.max(state.generation, controlState.revision + 1, (existing?.revision || 0) + 1);
    const workspace = {
      version: 2,
      mapping_authority: 'host',
      revision,
      session_token: SESSION_TOKEN,
      active_tab: SESSION_TOKEN,
      tabs: [{ token: SESSION_TOKEN, target_id: `target-a-${state.generation}` }],
    };
    await writeJson(fixture.workspacePath, workspace);
    controlState = { revision, owner: 'agent', lease: nextLeaseToken(), activeOperation: null };
    syncCurrentLease(workspace);
  };

  const leaseMatchesWorkspace = (value, workspace) => {
    if (!workspace || workspace.active_tab !== value.tabToken || workspace.session_token !== SESSION_TOKEN) return false;
    const tab = Array.isArray(workspace.tabs) ? workspace.tabs.find(candidate => candidate.token === value.tabToken) : null;
    if (!tab || tab.target_id !== value.targetId) return false;
    return controlState.owner === 'agent'
      && controlState.revision === value.revision
      && controlState.lease === value.lease;
  };

  const respond = async (request, response) => {
    await writeJson(
      join(requestDirectory, `${SESSION_TOKEN}-${request.request_id}.response`),
      {
        protocol_version: request.protocol_version,
        request_id: request.request_id,
        idempotency_key: request.idempotency_key,
        ...response,
      },
    );
    // Count accepted replies only after the real IPC response is published.
    // Idle progress, rejected requests and withheld responses cannot satisfy
    // the observer's synchronous barrier.
    if (request.operation === 'refresh_agent_input' && response.ok === true) {
      Atomics.add(workerProgress, inputReplySlot, 1);
      Atomics.notify(workerProgress, inputReplySlot);
    }
  };

  const recordOperation = async (operation) => {
    const event = { operation, at: Date.now() };
    if (operation === 'end_agent_operation') {
      // Capture an actual happens-before witness, rather than ordering wall
      // clocks from independent processes. The fake MCP appends completion
      // before writing its response; a premature host end cannot see it.
      event.completedToolCounts = {};
      progress('audit');
      const audit = await readFile(fixture.auditPath, 'utf8');
      progress('read');
      for (const line of audit.split('\n').slice(0, -1)) {
        if (!line) continue;
        const entry = JSON.parse(line);
        if (entry.kind === 'tool-complete') {
          event.completedToolCounts[entry.name] = (event.completedToolCounts[entry.name] || 0) + 1;
        }
      }
    }
    // Snapshot RPC may run while the audit read is pending. Publish the count,
    // log and completed witness together so it cannot observe a partial event.
    state.operationCalls.set(
      operation,
      (state.operationCalls.get(operation) || 0) + 1,
    );
    state.operationLog.push(operation);
    state.operationTimeline.push(event);
  };

  let stopped = false;
  let scheduled;
  let pendingPoll;
  const poll = async () => {
    if (stopped) return;
    progress('scan');
    if (state.failure) { progress('failed'); return; }
    try {
      if (
        state.deferredObservations.size === 0 &&
        state.pendingObservations.length
      ) {
        for (const operation of state.pendingObservations.splice(0)) {
          await recordOperation(operation);
        }
      }
      progress('directory');
      // Real host control and CDP do not synchronously wait for a filesystem
      // metadata call. The optional test barrier models a pending directory
      // read without consuming a worker thread or changing lease deadlines.
      await waitForBarrier(requestReadBarrier);
      // Separate the intentional barrier from actual filesystem completion.
      // The observer remains able to read this while that I/O is pending.
      progress('native-readdir');
      const names = (await readdir(requestDirectory)).sort((left, right) => (left < right ? -1 : left > right ? 1 : 0));
      progress('scan');
      const blockedRequestNames = new Set();
      const consumeTombstone = async (cancelName) => {
        if (!state.consumedTombstones.includes(cancelName)) state.consumedTombstones.push(cancelName);
        const stem = cancelName.slice(0, -'.cancelled'.length);
        const requestName = `${stem}.json`;
        blockedRequestNames.add(requestName);
        handled.add(requestName);
        await safeUnlink(join(requestDirectory, `${stem}.response`));
        await safeUnlink(join(requestDirectory, requestName));
        await safeUnlink(join(requestDirectory, cancelName));
      };
      // mod.rs:723-748: tombstones win over requests even when both artifacts
      // are already present when the scan wakes, and consuming the marker is
      // what ends the wrapper's 500ms late-response quarantine sweep.
      for (const name of names.filter(candidate => candidate.endsWith('.cancelled'))) {
        await consumeTombstone(name);
      }
      for (const name of names) {
        if (!name.endsWith('.json') || handled.has(name) || blockedRequestNames.has(name)) continue;
        const stem = name.slice(0, -'.json'.length);
        if (existsSync(join(requestDirectory, `${stem}.cancelled`))) {
          await consumeTombstone(`${stem}.cancelled`);
          continue;
        }
        progress('read');
        let raw;
        try { raw = await readFile(join(requestDirectory, name), 'utf8'); }
        catch (error) {
          // ENOENT/EPERM/EACCES/EBUSY are the documented Windows/Defender
          // transient read failures for a just-renamed request file. Both
          // races settle on a later poll tick, so only treat them as "nothing
          // to handle yet"; anything else is a real failure.
          if (['ENOENT', 'EPERM', 'EACCES', 'EBUSY'].includes(error?.code)) continue;
          throw error;
        }
        const request = JSON.parse(raw);
        if (state.deferredOperations.has(request.operation)) continue;
        handled.add(name);
        if (state.deferredObservations.has(request.operation)) {
          state.pendingObservations.push(request.operation);
        } else {
          await recordOperation(request.operation);
        }
        const finish = async (response) => {
          if (state.malformedOperationResponses.has(request.operation)) {
            await writeJson(
              join(requestDirectory, `${SESSION_TOKEN}-${request.request_id}.response`),
              { malformed: true },
            );
          } else {
            await respond(request, response);
          }
          await safeUnlink(join(requestDirectory, name));
        };

        if (request.operation === 'prepare') {
          state.prepareCalls += 1;
          if (state.preparePublishesWorkspace) await publishWorkspace();
          await finish({ ok: true, result: { ready: true } });
          continue;
        }

        const configuredError = state.operationErrors.get(request.operation);
        if (configuredError) {
          await finish({ ok: false, error: configuredError });
          continue;
        }

        if (request.operation === 'activate_tab') {
          if (typeof request.tab_token !== 'string' || !request.tab_token) {
            await finish({ ok: false, error: 'activate-tab request is missing tab_token' });
            continue;
          }
          const workspace = await readWorkspace();
          const tab = workspace?.tabs?.find((candidate) => candidate.token === request.tab_token);
          if (!tab) {
            await finish({ ok: false, error: workspace ? 'browser/page-not-found' : 'browser/workspace-unavailable' });
            continue;
          }
          // host.rs:1648-1665 + state.rs:841-862: activation switches
          // active_tab, bumps the control/workspace revision and issues a new
          // opaque lease, revoking the previous operation.
          const nextRevision = Math.max(Number(workspace.revision) || 0, controlState.revision) + 1;
          const lease = nextLeaseToken();
          const updatedWorkspace = { ...workspace, active_tab: tab.token, revision: nextRevision };
          await writeJson(fixture.workspacePath, updatedWorkspace);
          controlState = { revision: nextRevision, owner: 'agent', lease, activeOperation: null };
          syncCurrentLease(updatedWorkspace);
          await finish({
            ok: true,
            result: {
              sessionId: SESSION_ID,
              tabToken: tab.token,
              targetId: tab.target_id,
              revision: nextRevision,
              owner: 'agent',
              lease,
            },
          });
          continue;
        }

        if (request.operation === 'close_tab') {
          if (typeof request.tab_token !== 'string' || !request.tab_token) {
            await finish({ ok: false, error: 'close-tab request is missing tab_token' });
            continue;
          }
          const parsed = parseLeaseFields(request, true);
          if (parsed.error) { await finish({ ok: false, error: parsed.error }); continue; }
          if (parsed.value.tabToken !== request.tab_token) {
            await finish({ ok: false, error: 'close-tab authorization_tab_token must match the target tab' });
            continue;
          }
          const workspace = await readWorkspace();
          if (!workspace) { await finish({ ok: false, error: 'browser/workspace-unavailable' }); continue; }
          const closedIndex = workspace.tabs.findIndex(tab => tab.token === request.tab_token);
          if (closedIndex < 0) { await finish({ ok: false, error: 'browser/page-not-found' }); continue; }
          if (workspace.tabs.length <= 1) {
            await finish({ ok: false, error: 'At least one browser tab must remain' });
            continue;
          }
          const targetMatches = workspace.active_tab === parsed.value.tabToken
            && workspace.tabs[closedIndex]?.target_id === parsed.value.targetId;
          const operationMatches = controlState.activeOperation && sameLease(controlState.activeOperation, parsed.value);
          if (!targetMatches) {
            await finish({ ok: false, error: 'Agent mutation lease does not match the current host tab' });
            continue;
          }
          if (controlState.owner !== 'agent' || controlState.lease !== parsed.value.lease
            || controlState.revision !== parsed.value.revision || !operationMatches) {
            await finish({ ok: false, error: 'Agent mutation lease expired; the user may have taken over the browser' });
            continue;
          }
          const tabs = workspace.tabs.filter((tab) => tab.token !== request.tab_token);
          let activeTab = workspace.active_tab;
          if (activeTab === request.tab_token) {
            const fallback = Math.min(Math.max(0, closedIndex - 1), tabs.length - 1);
            activeTab = tabs[fallback].token;
          }
          const nextRevision = Math.max(Number(workspace.revision) || 0, controlState.revision) + 1;
          await writeJson(fixture.workspacePath, {
            ...workspace,
            revision: nextRevision,
            active_tab: activeTab,
            tabs,
          });
          controlState = { revision: nextRevision, owner: 'agent', lease: null, activeOperation: null };
          syncCurrentLease({ ...workspace, active_tab: activeTab, tabs });
          await finish({ ok: true, result: {} });
          continue;
        }

        if (request.operation === 'end_agent_operation') {
          const parsed = parseLeaseFields(request, false);
          if (parsed.error) { await finish({ ok: false, error: parsed.error }); continue; }
          // mod.rs:1564-1568 + state.rs:1154-1177: end is best-effort once
          // fields parse; only a matching active operation is closed, and the
          // underlying active lease is cleared without rejecting stale callers.
          if (controlState.activeOperation && sameLease(controlState.activeOperation, parsed.value)) {
            controlState = { ...controlState, lease: null, activeOperation: null };
            syncCurrentLease({ tabs: [], active_tab: null });
          }
          await finish({ ok: true, result: {} });
          continue;
        }

        if ([
          'assert_host_lease',
          'begin_agent_operation',
          'refresh_agent_input',
          'refresh_agent_operation',
        ].includes(request.operation)) {
          const parsed = parseLeaseFields(request, false);
          if (parsed.error) { await finish({ ok: false, error: parsed.error }); continue; }
          const workspace = await readWorkspace();
          let valid = leaseMatchesWorkspace(parsed.value, workspace);
          if (request.operation === 'begin_agent_operation' && valid && controlState.activeOperation) {
            const active = controlState.activeOperation;
            valid = sameLease(active, parsed.value)
              && active.callerPid === (request.caller_pid ?? null)
              && active.wrapperInstanceNonce === (request.wrapper_instance_nonce ?? '');
          } else if (request.operation !== 'begin_agent_operation' && request.operation !== 'assert_host_lease') {
            valid = valid && Boolean(controlState.activeOperation)
              && sameLease(controlState.activeOperation, parsed.value);
          }
          if (!valid) {
            const error = request.operation === 'assert_host_lease'
              ? 'browser host lease expired; the user may have taken over the page'
              : request.operation === 'begin_agent_operation'
                ? 'browser host lease expired; tool execution was blocked'
                : request.operation === 'refresh_agent_input'
                  ? 'browser/agent-input-refresh-rejected: tool operation ended or its lease expired'
                  : 'browser/agent-operation-refresh-rejected: tool operation ended or its lease expired';
            await finish({ ok: false, error });
            continue;
          }
          if (request.operation === 'begin_agent_operation') {
            controlState = {
              ...controlState,
              activeOperation: {
                ...parsed.value,
                callerPid: request.caller_pid ?? null,
                wrapperInstanceNonce: request.wrapper_instance_nonce ?? '',
              },
            };
          }
          await finish({ ok: true, result: {} });
          continue;
        }

        await finish({ ok: false, error: `unexpected operation: ${request.operation}` });
      }
    } catch (error) {
      state.failure = error;
      progress('failed');
    }
    if (!state.failure) progress('idle');
  };
  // Keep one owned read/write sequence in flight; notifications coalesce.
  // Notifications are hints only: keep a bounded fallback for lost/coalesced
  // Windows events, still well below the unchanged 400ms host-refresh deadline.
  const schedule = () => {
    if (stopped || scheduled || pendingPoll) return;
    scheduled = setImmediate(() => {
      scheduled = undefined;
      pendingPoll = poll().finally(() => { pendingPoll = undefined; });
    });
  };
  const watcher = watchRequests ? watch(requestDirectory, schedule) : null;
  const watcherExit = watcher ? new Promise(resolve => { watcher.once('close', resolve); }) : Promise.resolve();
  watcher?.on('error', error => { state.failure ||= error; progress('failed'); });
  const timer = setInterval(schedule, HOST_POLL_INTERVAL_MS);
  let closing;

  return {
    state,
    stopSessionA() {
      try { unlinkSync(fixture.workspacePath); } catch { /* already stopped */ }
    },
    close() {
      return closing ||= (async () => {
        hostControlPhaseDiagnostic(phaseDiagnostics, 'model_close_enter');
        stopped = true;
        clearInterval(timer);
        if (scheduled) clearImmediate(scheduled);
        hostControlPhaseDiagnostic(phaseDiagnostics, 'model_timers_cleared');
        if (watcher) hostControlPhaseDiagnostic(phaseDiagnostics, 'model_watch_close_enter');
        if (watcher) { watcher.close(); await watcherExit; }
        if (watcher) hostControlPhaseDiagnostic(phaseDiagnostics, 'model_watch_close_done');
        hostControlPhaseDiagnostic(phaseDiagnostics, 'model_pending_poll_enter');
        await pendingPoll;
        hostControlPhaseDiagnostic(phaseDiagnostics, 'model_pending_poll_done');
        hostControlPhaseDiagnostic(phaseDiagnostics, 'model_close_awaits_done');
        if (state.failure) throw state.failure;
      })();
    },
  };
}

// The real host is independent of the MCP test coordinator. Keep the model,
// request poller and CDP endpoint together in an owned worker as well: blocking
// an observer must not suppress the host's 400ms input-refresh replies.
export async function createBrowserWrapperHost(fixture, identity, {
  scope = fixtureScope, watchRequests = true, requestReadBarrier, configurationReplyBarrier,
  phaseDiagnostics = false,
} = {}) {
  if (typeof watchRequests !== 'boolean') throw new TypeError('watchRequests must be boolean');
  if (typeof phaseDiagnostics !== 'boolean') throw new TypeError('phaseDiagnostics must be boolean');
  for (const barrier of [requestReadBarrier, configurationReplyBarrier]) {
    if (barrier !== undefined && (!(barrier instanceof SharedArrayBuffer)
      || barrier.byteLength !== Int32Array.BYTES_PER_ELEMENT)) throw new TypeError('invalid host fixture barrier');
  }
  const { port1, port2 } = new MessageChannel();
  const sharedProgress = new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT * 4);
  const observedProgress = new Int32Array(sharedProgress);
  const diagnostic = () => ({
    phase: progressPhases[Atomics.load(observedProgress, 0)] || 'unknown',
    sequence: Atomics.load(observedProgress, 2),
    ageMs: Math.max(0, Math.trunc(performance.now()) - Atomics.load(observedProgress, 1)),
    inputRefreshReplies: Atomics.load(observedProgress, inputReplySlot),
    exited,
  });
  let worker;
  let exited = false;
  let serverClosed = false;
  let revision = 0;
  let next = 0;
  let expectedShutdown = false;
  let terminalFailure = null;
  let reportedHostFailure = null;
  let unreportedHostFailure = null;
  let readyResolve;
  let readyReject;
  let exitResolve;
  const pending = new Map();
  const ready = new Promise((resolve, reject) => { readyResolve = resolve; readyReject = reject; });
  const exit = new Promise(resolve => { exitResolve = resolve; });

  const rejectPending = error => {
    readyReject(error);
    for (const waiter of pending.values()) {
      clearTimeout(waiter.timer);
      waiter.reject(error);
    }
    pending.clear();
  };
  const rpc = (command, values = {}) => {
    if (terminalFailure) return Promise.reject(terminalFailure);
    if (exited) return Promise.reject(new Error('browser host fixture worker has exited'));
    const id = ++next;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (command === 'configure') hostControlPhaseDiagnostic(phaseDiagnostics, 'main_timeout_configure', exited);
        if (command === 'stop_polling') hostControlPhaseDiagnostic(phaseDiagnostics, 'main_timeout_stop_polling', exited);
        if (command === 'shutdown') hostControlPhaseDiagnostic(phaseDiagnostics, 'main_timeout_shutdown', exited);
        pending.delete(id);
        reject(new Error(`browser host fixture ${command} acknowledgement timed out; progress=${JSON.stringify(diagnostic())}`));
      }, 5_000);
      pending.set(id, { resolve, reject, timer });
      try { port1.postMessage({ id, command, expectedRevision: revision, ...values }); }
      catch (error) { pending.delete(id); clearTimeout(timer); reject(error); }
    });
  };
  port1.on('message', message => {
    if (message?.ready === true) { readyResolve(message); return; }
    const waiter = pending.get(message?.id);
    if (!waiter) return;
    pending.delete(message.id);
    clearTimeout(waiter.timer);
    if (message.error) waiter.reject(new Error(message.error));
    else waiter.resolve(message.value);
  });

  let release;
  try { release = scope.register({
    kind: 'worker',
    close: async () => {
      try {
        if (worker && !exited) {
          try {
            hostControlPhaseDiagnostic(phaseDiagnostics, 'main_shutdown_rpc_enter', exited);
            const result = await rpc('shutdown');
            hostControlPhaseDiagnostic(phaseDiagnostics, 'main_shutdown_rpc_ack', exited);
            if (result?.serverClosed !== true || result?.pollerStopped !== true) {
              throw new Error('browser host fixture shutdown was not acknowledged');
            }
            if (result.modelFailure && result.modelFailure !== reportedHostFailure) {
              unreportedHostFailure = new Error(result.modelFailure);
            }
            serverClosed = true;
            expectedShutdown = true;
            port1.postMessage({ command: 'ack_shutdown' });
            hostControlPhaseDiagnostic(phaseDiagnostics, 'main_shutdown_ack_sent', exited);
            let exitTimer;
            try {
              hostControlPhaseDiagnostic(phaseDiagnostics, 'main_exit_wait_enter', exited);
              await Promise.race([exit, new Promise((resolve, reject) => {
                exitTimer = setTimeout(() => reject(new Error('browser host fixture worker exit was not confirmed')), 2_000);
              })]);
              hostControlPhaseDiagnostic(phaseDiagnostics, 'main_exit_wait_done', exited);
            } finally { clearTimeout(exitTimer); }
          } finally {
            // The exact worker object is the ownership capability. Even a
            // lost control response must not leave its timer/server alive.
            const diagnosticTermination = phaseDiagnostics && !exited;
            if (diagnosticTermination) hostControlPhaseDiagnostic(phaseDiagnostics, 'main_terminate_enter', exited);
            if (!exited) await worker.terminate();
            if (diagnosticTermination) hostControlPhaseDiagnostic(phaseDiagnostics, 'main_terminate_done', exited);
          }
        }
      } finally {
        hostControlPhaseDiagnostic(phaseDiagnostics, 'main_release_finally', exited);
        if (!worker) exited = true;
        port1.close();
        if (!worker) port2.close();
      }
      if (terminalFailure) throw terminalFailure;
      if (unreportedHostFailure) throw unreportedHostFailure;
    },
    verify: () => exited && terminalFailure === null,
  }); } catch (primary) {
    port1.close();
    port2.close();
    throw primary;
  }

  try {
    worker = new Worker(new URL(import.meta.url), {
      workerData: {
        kind: 'pinvou-browser-fixture-host-v1',
        fixture: { root: fixture.root, workspacePath: fixture.workspacePath, portPath: fixture.portPath, auditPath: fixture.auditPath },
        identity,
        control: port2,
        sharedProgress,
        watchRequests,
        requestReadBarrier,
        configurationReplyBarrier,
        phaseDiagnostics,
      },
      transferList: [port2],
    });
    worker.on('error', error => {
      terminalFailure ||= error;
      rejectPending(terminalFailure);
    });
    worker.once('exit', code => {
      exited = true;
      hostControlPhaseDiagnostic(phaseDiagnostics, 'main_worker_exit', exited);
      if (!expectedShutdown || code !== 0) {
        terminalFailure ||= new Error(`browser host fixture worker exited unexpectedly (${code})`);
      }
      port1.close();
      rejectPending(terminalFailure || new Error(`browser host fixture worker exited (${code})`));
      exitResolve(code);
    });
    let startupTimer;
    try {
      await Promise.race([ready, new Promise((resolve, reject) => {
        startupTimer = setTimeout(() => reject(new Error('browser host fixture startup timed out')), 10_000);
      })]);
    } finally { clearTimeout(startupTimer); }
  } catch (primary) {
    try { await release(); }
    catch (cleanup) { throw new AggregateError([primary, cleanup], 'browser host fixture startup and cleanup failed', { cause: cleanup }); }
    throw primary;
  }

  fixture.cdp = {
    get listening() { return !exited && !serverClosed; },
    close(callback) { release().then(() => callback(), callback); },
  };
  const configure = async change => {
    const result = await rpc('configure', { change });
    if (result?.revision !== revision + 1) throw new Error('browser host fixture configuration revision mismatch');
    revision = result.revision;
  };
  let stopPollingPromise;
  let closePromise;
  return {
    // Shared counters remain readable when the worker cannot acknowledge RPC.
    // No fixture paths, host/tool messages, request payloads or identities.
    diagnostic,
    waitForInputRefreshesWhileBlocked(count, { minBlockedMs = 0, timeoutMs = 10_000 } = {}) {
      if (!Number.isSafeInteger(count) || count < 1 || count > 100
        || !Number.isFinite(timeoutMs) || timeoutMs < 1 || timeoutMs > 10_000
        || !Number.isFinite(minBlockedMs) || minBlockedMs < 0 || minBlockedMs >= timeoutMs) {
        throw new RangeError('invalid blocked-observer barrier');
      }
      const started = performance.now();
      const before = Atomics.load(observedProgress, inputReplySlot);
      while (true) {
        const after = Atomics.load(observedProgress, inputReplySlot);
        const blockedMs = performance.now() - started;
        if (after - before >= count && blockedMs >= minBlockedMs) return { before, after, blockedMs };
        const remaining = timeoutMs - blockedMs;
        if (remaining <= 0) {
          throw new Error('blocked observer did not receive real input refresh replies: '
            + JSON.stringify({ expected: count, received: after - before, progress: diagnostic() }));
        }
        const untilMinimum = after - before >= count ? minBlockedMs - blockedMs : remaining;
        Atomics.wait(observedProgress, inputReplySlot, after, Math.max(1, Math.min(remaining, untilMinimum)));
      }
    },
    async snapshot() {
      const result = await rpc('snapshot');
      if (result?.revision !== revision) throw new Error('browser host fixture snapshot revision mismatch');
      return result.state;
    },
    setOperationError: (key, value) => configure({ field: 'operationErrors', action: 'set', key, value }),
    clearOperationError: key => configure({ field: 'operationErrors', action: 'delete', key }),
    deferOperation: (key, enabled) => configure({ field: 'deferredOperations', action: enabled ? 'add' : 'delete', key }),
    freezeObservations: (key, enabled) => configure({ field: 'deferredObservations', action: enabled ? 'add' : 'delete', key }),
    malformResponse: (key, enabled) => configure({ field: 'malformedOperationResponses', action: enabled ? 'add' : 'delete', key }),
    setPreparePublishesWorkspace: value => configure({ field: 'preparePublishesWorkspace', action: 'set', value }),
    stopSessionA() { try { unlinkSync(fixture.workspacePath); } catch { /* already stopped, matching the original fixture */ } },
    stopPolling() {
      stopPollingPromise ||= (async () => {
        if (exited) return;
        hostControlPhaseDiagnostic(phaseDiagnostics, 'main_stop_polling_enter', exited);
        try { await rpc('stop_polling'); }
        catch (error) { reportedHostFailure = error.message; throw error; }
        hostControlPhaseDiagnostic(phaseDiagnostics, 'main_stop_polling_ack', exited);
      })();
      return stopPollingPromise;
    },
    // Full, idempotent release: stops polling, closes the worker's CDP server
    // and control port, joins the worker thread and closes the main port so a
    // caller process can exit naturally without killing process groups.
    close() {
      closePromise ||= release();
      return closePromise;
    },
  };
}

async function serveHostWorker({ fixture, identity, control, sharedProgress, watchRequests, requestReadBarrier, configurationReplyBarrier, phaseDiagnostics = false }) {
  workerProgress = new Int32Array(sharedProgress);
  progress('starting');
  const cdp = createServer((request, response) => {
    progress('cdp');
    if (request.url === '/json/version') {
      response.writeHead(200, { 'content-type': 'application/json' });
      response.end('{"webSocketDebuggerUrl":"ws://127.0.0.1/devtools/browser/fake"}');
    } else { response.writeHead(404); response.end(); }
  });
  await new Promise((resolve, reject) => { cdp.once('error', reject); cdp.listen(0, '127.0.0.1', resolve); });
  await atomicWriteJson(fixture.portPath, { port: cdp.address().port, owner: 'app' });
  const model = createFakeHostModel(fixture, identity, watchRequests, requestReadBarrier, phaseDiagnostics);
  let revision = 0;
  let pollerStopped = false;
  let shuttingDown = false;
  let commands = Promise.resolve();
  let stopping;
  const stopPoller = () => stopping ||= (async () => {
    hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_stop_poller_enter');
    pollerStopped = true;
    await model.close();
    hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_stop_poller_done');
  })();
  const configure = change => {
    const { field, action, key, value } = change ?? {};
    if (field === 'preparePublishesWorkspace' && action === 'set' && typeof value === 'boolean') {
      model.state.preparePublishesWorkspace = value;
    } else if (field === 'operationErrors' && typeof key === 'string') {
      if (action === 'set' && typeof value === 'string') model.state.operationErrors.set(key, value);
      else if (action === 'delete') model.state.operationErrors.delete(key);
      else throw new Error('invalid browser host fixture map configuration');
    } else if (['deferredOperations', 'deferredObservations', 'malformedOperationResponses'].includes(field) && typeof key === 'string') {
      if (action === 'add') model.state[field].add(key);
      else if (action === 'delete') model.state[field].delete(key);
      else throw new Error('invalid browser host fixture set configuration');
    } else throw new Error('invalid browser host fixture configuration');
    revision += 1;
    return { revision };
  };
  const execute = async request => {
    progress('control');
    if (request.command === 'configure') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_execute_configure');
    if (request.command === 'stop_polling') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_execute_stop_polling');
    if (request.command === 'shutdown') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_execute_shutdown');
    if (shuttingDown) throw new Error('browser host fixture is shutting down');
    // The transferred control port owns this worker. Retirement must remain
    // possible after a timed-out configure was applied but its reply was lost.
    if (!['stop_polling', 'shutdown'].includes(request.command) && request.expectedRevision !== revision) {
      throw new Error('browser host fixture stale configuration revision');
    }
    switch (request.command) {
      case 'configure': return configure(request.change);
      case 'snapshot': return { revision, state: model.state };
      case 'stop_polling': await stopPoller(); return { pollerStopped };
      case 'shutdown': {
        shuttingDown = true;
        let modelFailure = null;
        try { await stopPoller(); } catch (error) { modelFailure = error; }
        modelFailure ||= model.state.failure;
        try {
          hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_server_close_enter');
          await new Promise((resolve, reject) => { cdp.close((error) => { if (error) reject(error); else resolve(); }); });
          hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_server_close_done');
        } catch (cleanup) {
          if (modelFailure) throw new Error(`${modelFailure.message}; browser host server cleanup also failed: ${cleanup.message}`, { cause: cleanup });
          throw cleanup;
        }
        hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_shutdown_reply');
        return { pollerStopped, serverClosed: !cdp.listening, modelFailure: modelFailure?.message || null };
      }
      default: throw new Error('unknown browser host fixture command');
    }
  };
  control.on('message', request => {
    if (request?.command === 'ack_shutdown' && shuttingDown) hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_ack_received');
    if (request?.command === 'ack_shutdown' && shuttingDown) { control.close(); return; }
    if (request?.command === 'configure') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_message_configure');
    if (request?.command === 'stop_polling') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_message_stop_polling');
    if (request?.command === 'shutdown') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_message_shutdown');
    commands = commands.then(async () => {
      try {
        const value = await execute(request);
        if (request.command === 'configure') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_configure_barrier_enter');
        if (request.command === 'configure') await waitForBarrier(configurationReplyBarrier);
        if (request.command === 'configure') hostControlPhaseDiagnostic(phaseDiagnostics, 'worker_configure_barrier_done');
        control.postMessage({ id: request.id, value });
      }
      catch (error) { control.postMessage({ id: request.id, error: error?.message || 'browser host fixture command failed' }); }
    });
  });
  control.postMessage({ ready: true });
}

if (!isMainThread && workerData?.kind === 'pinvou-browser-fixture-host-v1') {
  await serveHostWorker(workerData);
}
