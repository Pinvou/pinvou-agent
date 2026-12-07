import { spawn } from 'node:child_process';
import { monitorEventLoopDelay, performance } from 'node:perf_hooks';
import { StringDecoder } from 'node:string_decoder';

// Observed lifecycle of children created here. A signal-terminated child keeps
// exitCode null forever, so callers must never infer liveness from it alone.
const lifecycle = new WeakMap();

export function spawnNdjsonChild({
  args,
  env = process.env,
  stderr = 'capture',
  timeoutMs = 10_000,
  collectResponses = false,
  unrefTimeout = false,
}) {
  const startedAt = performance.now();
  const child = spawn(process.execPath, args, {
    stdio: ['pipe', 'pipe', stderr === 'inherit' ? 'inherit' : 'pipe'],
    env,
  });
  let stdout = '';
  let stderrOutput = '';
  let nextId = 1;
  const pending = new Map();
  const responses = [];
  let spawnedAt = null;
  let exitedAt = null;
  let closedAt = null;
  let stdoutBytes = 0;
  let stderrBytes = 0;
  let lastStdoutAt = null;
  let malformedLines = 0;
  const state = { exited: false, closed: false };
  lifecycle.set(child, state);
  child.once('spawn', () => { spawnedAt = performance.now(); });
  child.once('exit', () => { state.exited = true; exitedAt = performance.now(); });
  child.once('close', () => { state.closed = true; closedAt = performance.now(); });
  // Counters and lifecycle only: never serialize protocol messages or env.
  const diagnostic = () => ({
    pid: child.pid ?? null,
    spawned: spawnedAt !== null,
    spawnElapsedMs: spawnedAt === null ? null : spawnedAt - startedAt,
    ageMs: performance.now() - startedAt,
    exited: exitedAt !== null,
    closed: closedAt !== null,
    exitCode: child.exitCode,
    signalCode: child.signalCode,
    stdoutBytes,
    stderrBytes: child.stderr ? stderrBytes : null,
    lastStdoutAgeMs: lastStdoutAt === null ? null : performance.now() - lastStdoutAt,
    pendingRequests: pending.size,
    malformedLines,
  });
  const observerDelay = monitorEventLoopDelay({ resolution: 20 });
  observerDelay.enable();
  child.once('close', () => observerDelay.disable());

  // Remove a waiter and release everything it holds. Every settle path goes
  // through here so no timer or loop reference can outlive its request.
  const retire = (id) => {
    const waiter = pending.get(id);
    if (!waiter) return null;
    pending.delete(id);
    clearTimeout(waiter.timeout);
    waiter.release();
    return waiter;
  };

  child.stderr?.on('data', (chunk) => { stderrBytes += chunk.length; stderrOutput += chunk; });
  // Decode incrementally: a multi-byte character split across chunks must not
  // be replaced by U+FFFD before the line is parsed.
  const stdoutDecoder = new StringDecoder('utf8');
  child.stdout.on('data', (chunk) => {
    stdoutBytes += chunk.length;
    lastStdoutAt = performance.now();
    stdout += stdoutDecoder.write(chunk);
    let newline;
    while ((newline = stdout.indexOf('\n')) >= 0) {
      const line = stdout.slice(0, newline);
      stdout = stdout.slice(newline + 1);
      if (!line.trim()) continue;
      let message;
      try {
        message = JSON.parse(line);
      } catch (error) {
        // A malformed line must surface through the pending requests'
        // rejection path (with the driver's stderr/exit diagnostics) instead
        // of escaping the data handler as an uncaught exception.
        malformedLines++;
        for (const waiter of pending.values()) {
          clearTimeout(waiter.timeout);
          waiter.release();
          waiter.reject(new Error(`ndjson child wrote a non-JSON line: ${error.message}; line: ${line.slice(0, 200)}`));
        }
        pending.clear();
        // Keep draining: a valid response that arrived after the garbage line
        // in the same chunk must not wait for the child's next write.
        continue;
      }
      if (collectResponses) responses.push(message);
      const waiter = retire(message.id);
      if (!waiter) continue;
      waiter.resolve(message);
    }
  });

  const send = (message) => child.stdin.write(`${JSON.stringify(message)}\n`);
  const startRequest = (method, params = {}, options) => {
    // Preserve the numeric main caller and the labelled per-request options.
    const { timeoutMs: requestTimeoutMs = timeoutMs, label = method } =
      typeof options === 'number' ? { timeoutMs: options } : options ?? {};
    const id = nextId++;
    const requestedAt = performance.now();
    const cpuAtRequest = process.cpuUsage();
    // An unref'd deadline cannot settle an awaited request once nothing else
    // refs the loop. Hold a reference for exactly as long as the request is
    // pending; retire() releases it, so a settled request never holds the loop.
    const keepAlive = unrefTimeout ? setInterval(() => {}, 60_000) : null;
    const release = () => { if (keepAlive) clearInterval(keepAlive); };
    const response = new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        if (!retire(id)) return;
        const cpu = process.cpuUsage(cpuAtRequest);
        const observedMs = performance.now() - requestedAt;
        const observation = { ...diagnostic(), deadlineMs: requestTimeoutMs, observedMs,
          timerDelayMs: Math.max(0, observedMs - requestTimeoutMs),
          observerProcessCpuMs: (cpu.user + cpu.system) / 1000 };
        const observer = JSON.stringify({
          observer_elapsed_ms: Math.round(observedMs),
          observer_loop_max_delay_ms: Math.round(observerDelay.max / 1e6),
          child_exit_code: child.exitCode,
        });
        const error = new Error(`${label} timed out after ${requestTimeoutMs}ms (request ${id}); observer: ${observer}; child stderr: ${stderrOutput}; observation: ${JSON.stringify(observation)}`);
        error.childDiagnostic = observation;
        reject(error);
      }, requestTimeoutMs);
      if (unrefTimeout) timeout.unref();
      pending.set(id, { resolve, reject, timeout, release });
    });
    send({ jsonrpc: '2.0', id, method, params });
    return { id, response };
  };

  return {
    child,
    responses,
    stderrText: () => stderrOutput,
    diagnostic,
    send,
    notify(method, params = {}) {
      send({ jsonrpc: '2.0', method, params });
    },
    startRequest,
    request(method, params = {}, options) {
      return startRequest(method, params, options).response;
    },
    dropRequest(id, resolution) {
      const waiter = retire(id);
      if (!waiter) return;
      if (arguments.length > 1) waiter.resolve(resolution);
    },
  };
}

export async function stopNdjsonChild(child, graceMs = 500) {
  const state = lifecycle.get(child);
  // A signal-terminated child keeps exitCode null, so exitCode alone cannot
  // decide whether the child already exited.
  const exited = () => state ? state.exited : (child.exitCode !== null || child.signalCode !== null);
  const closed = () => state ? state.closed : false;
  // A refed deadline keeps the cleanup alive until the wait settles; clearing
  // it as soon as the event wins avoids holding the loop for the whole grace.
  const settleWithin = (event) => new Promise((resolve) => {
    const timer = setTimeout(resolve, graceMs);
    child.once(event, () => { clearTimeout(timer); resolve(); });
  });
  if (!exited()) {
    if (child.stdin && !child.stdin.destroyed && !child.stdin.writableEnded) child.stdin.end();
    await settleWithin('exit');
  }
  if (!exited()) child.kill('SIGKILL');
  // Waiting for 'close' lets the stdio handles retire with the child. It runs
  // on every path, including a prompt exit and an already signalled child.
  if (!closed()) await settleWithin('close');
}
