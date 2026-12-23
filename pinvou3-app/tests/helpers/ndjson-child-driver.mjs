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
  let stderrTail = Buffer.alloc(0);
  let nextId = 1;
  const pending = new Map();
  const responses = [];
  let spawnedAt = null;
  let exitedAt = null;
  let closedAt = null;
  let stdoutBytes = 0;
  // Diagnostics embed the child's stderr verbatim; a chatty child (the
  // wrapper logs phase diagnostics on every lifecycle edge) would grow this
  // without bound for the whole child lifetime. Keep the last 64 KiB of raw
  // bytes - far above any assertion content the consumers match on - plus the
  // running byte count so truncation stays visible.
  const STDERR_TAIL_BYTES = 64 * 1024;
  let stderrBytes = 0;
  let lastStdoutAt = null;
  let malformedLines = 0;
  // Kept (bounded excerpt only) so a dropped line is inspectable by a caller
  // instead of vanishing; never holds protocol params or env. A garbage-line
  // flood would grow the store without bound for the whole child lifetime, so
  // only the first MALFORMED_EXCERPT_LIMIT excerpts are retained while the
  // malformedLines counter keeps the true total.
  const MALFORMED_EXCERPT_LIMIT = 50;
  const malformed = [];
  const state = { exited: false, closed: false };
  lifecycle.set(child, state);
  child.once('spawn', () => { spawnedAt = performance.now(); });
  child.once('exit', () => { state.exited = true; exitedAt = performance.now(); });
  child.once('close', () => { state.closed = true; closedAt = performance.now(); });
  // Spawn failures (ENOENT, EACCES, ...) emit 'error' with no 'exit'/'close'
  // on some paths. Without a listener the event throws uncaught and kills the
  // runner; with one, the error is recorded, surfaced, and every pending
  // request settles promptly instead of waiting out its deadline.
  let spawnError = null;
  let fatalTransportError = null;
  const failPending = (cause, prefix) => {
    fatalTransportError ||= cause;
    for (const id of [...pending.keys()]) {
      const waiter = retire(id);
      if (!waiter) continue;
      const observation = diagnostic();
      const failure = new Error(`${prefix} ${id}; ${cause?.message || cause}; observation: ${JSON.stringify(observation)}`);
      failure.childDiagnostic = observation;
      waiter.promise?.catch(() => {});
      waiter.reject(failure);
    }
  };
  child.on('error', (error) => {
    spawnError = error;
    process.stderr.write(`[ndjson-child-driver] child error: ${error.message}\n`);
    failPending(error, 'ndjson child error before answering request');
  });
  // A fatal stdin error (EPIPE, stream destroyed) means no write can be
  // answered; retire every pending request now instead of waiting for 'close'
  // or each per-request deadline. Subsequent requests fail immediately too.
  child.stdin?.on('error', (error) => {
    process.stderr.write(`[ndjson-child-driver] child stdin error: ${error.message}\n`);
    failPending(error, 'ndjson child stdin failed before answering request');
  });
  // Counters and lifecycle only: never serialize protocol messages or env.
  const diagnostic = () => ({
    pid: child.pid ?? null,
    spawned: spawnedAt !== null,
    spawnError: spawnError ? spawnError.message : null,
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
  // A child that exits while a request is still pending can never answer it.
  // Waiting out the full per-request deadline would report that as a timeout,
  // which misattributes a dead child to a slow one. 'close' (not 'exit') is the
  // right hook: stdout is fully drained by then, so a response written just
  // before exit has already settled its request.
  child.once('close', () => {
    for (const id of [...pending.keys()]) {
      const waiter = retire(id);
      if (!waiter) continue;
      const observation = diagnostic();
      const error = new Error(
        `ndjson child closed before answering request ${id}; child stderr: ${stderrText()}; observation: ${JSON.stringify(observation)}`,
      );
      error.childDiagnostic = observation;
      // A caller that started a request and then abandoned it without ever
      // awaiting must not turn this new settle path into an unhandled
      // rejection. Marking the promise handled does not hide anything from a
      // caller that does await it — it still receives the rejection.
      waiter.promise?.catch(() => {});
      waiter.reject(error);
    }
  });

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

  // The tail is accumulated as bytes: slicing the decoded string would count
  // UTF-16 code units instead of bytes and would mangle a multi-byte character
  // split across a chunk boundary. Decoding happens only at report/attach
  // time; a truncation cut may split one leading multi-byte character, which
  // is acceptable for diagnostics output.
  child.stderr?.on('data', (chunk) => {
    const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    stderrBytes += bytes.length;
    stderrTail = Buffer.concat([stderrTail, bytes]).subarray(-STDERR_TAIL_BYTES);
  });
  const stderrText = () => stderrTail.toString('utf8');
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
        // Real mechanism: an unparseable line used to reach a bare
        // JSON.parse inside this 'data' handler, so the SyntaxError escaped the
        // handler and killed the process. This catch exists to keep that from
        // happening — it is not a pre-existing rejection path.
        //
        // A non-JSON line carries no id, so it cannot be attributed to any one
        // request. Rejecting every pending waiter would be wrong: the very next
        // line may be the valid response for one of them (see the drain note
        // below). So nothing is rejected here — the line is recorded, surfaced
        // on stderr, and each pending request still settles on its own response
        // or its own deadline.
        malformedLines++;
        const excerpt = line.slice(0, 200);
        if (malformed.length < MALFORMED_EXCERPT_LIMIT) malformed.push({ error: error.message, line: excerpt });
        process.stderr.write(
          `[ndjson-child-driver] dropped a non-JSON stdout line: ${error.message}; line: ${excerpt}\n`,
        );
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
    // setTimeout(fn, 0/-5/n) fires on the next tick and would report an
    // instant bogus timeout; every other budget in the fixture helpers
    // validates, so the per-request override does too.
    if (!Number.isSafeInteger(requestTimeoutMs) || requestTimeoutMs < 1) {
      throw new Error(`ndjson request budget must be a positive integer (ms); got ${requestTimeoutMs}`);
    }
    const id = nextId++;
    if (state.closed || state.exited || closedAt !== null || fatalTransportError || spawnError) {
      const reason = fatalTransportError
        ? `stdin/transport error: ${fatalTransportError.message}`
        : state.closed || closedAt !== null ? 'closed' : 'exited';
      const observation = { ...diagnostic(), reason: `child ${reason}` };
      const error = new Error(`ndjson child is closed/exited (${reason}) before request ${id} (${label}); observation: ${JSON.stringify(observation)}`);
      error.childDiagnostic = observation;
      return { id, response: Promise.reject(error) };
    }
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
        const error = new Error(`${label} timed out after ${requestTimeoutMs}ms (request ${id}); observer: ${observer}; child stderr: ${stderrText()}; observation: ${JSON.stringify(observation)}`);
        error.childDiagnostic = observation;
        reject(error);
      }, requestTimeoutMs);
      if (unrefTimeout) timeout.unref();
      pending.set(id, { resolve, reject, timeout, release, promise: null });
    });
    // Assigned after the executor returns: inside it `response` is still in TDZ.
    pending.get(id).promise = response;
    try {
      send({ jsonrpc: '2.0', id, method, params });
    } catch (error) {
      failPending(error, 'ndjson child write failed before answering request');
    }
    return { id, response };
  };

  return {
    child,
    responses,
    stderrText,
    diagnostic,
    droppedLines: () => malformed.map((entry) => ({ ...entry })),
    droppedLineCount: () => malformedLines,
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

export async function stopNdjsonChild(child, graceMs = 4_000) {
  if (!Number.isFinite(graceMs) || graceMs <= 0) {
    throw new RangeError(`ndjson stop graceMs must be positive (ms); got ${graceMs}`);
  }
  const state = lifecycle.get(child);
  let observedExit = false;
  let observedClose = false;
  const onExit = () => { observedExit = true; };
  const onClose = () => { observedClose = true; };
  child.on('exit', onExit);
  child.on('close', onClose);
  // A signal-terminated child keeps exitCode null, so exitCode alone cannot
  // decide whether the child already exited.
  const exited = () => observedExit || (state ? state.exited : (child.exitCode !== null || child.signalCode !== null));
  const closed = () => observedClose || Boolean(state?.closed);
  // Bounded wait that also removes its event listener on timeout so a child
  // that never closes cannot accumulate listeners across cleanup attempts.
  const settleWithin = (event, isDone, timeoutMs) => new Promise((resolve) => {
    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      child.off(event, onEvent);
      resolve(value);
    };
    const onEvent = () => { if (isDone()) finish(true); };
    const timer = setTimeout(() => finish(isDone()), timeoutMs);
    child.on(event, onEvent);
    onEvent();
  });

  try {
    // The wrapper escalates its own MCP children SIGTERM -> 3s -> SIGKILL, so the
    // default grace lets that cleanup finish instead of orphaning grandchildren.
    if (!exited()) {
      if (child.stdin && !child.stdin.destroyed && !child.stdin.writableEnded) {
        try { child.stdin.end(); } catch { /* already closing */ }
      }
      await settleWithin('exit', exited, graceMs);
    }
    if (!exited()) {
      try { child.kill('SIGKILL'); } catch { /* already gone */ }
    }
    if (!closed()) {
      const closeBoundMs = exited() ? graceMs : Math.max(graceMs, 5_000);
      await settleWithin('close', closed, closeBoundMs);
    }
    if (!closed()) {
      throw new Error(`ndjson child close was not confirmed within ${graceMs}ms grace (pid=${child.pid ?? 'unknown'})`);
    }
  } finally {
    child.off('exit', onExit);
    child.off('close', onClose);
  }
}
