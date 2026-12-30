import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createHash, randomUUID } from 'node:crypto';

// Per-resource close budget. A real browser shutdown (measured browser.close()
// at 10.5s) does not fit a 10s budget, so the shared default leaves headroom
// instead of deterministically burning the whole deadline and filing an
// unconfirmed receipt. Every resource stays bounded: the deadline is still a
// hard timeout, never an unbounded wait.
export const DEFAULT_CLOSE_TIMEOUT_MS = 30_000;
export const MAX_CLOSE_TIMEOUT_MS = 120_000;

// Last-resort hang guard: one unref'd deadline per scope, armed at the first
// registration and only firing while the scope was never closed. Generous
// enough for the slowest legitimate suite (real-browser teardown legs run well
// under a minute); small enough to turn a silent CI hang into a loud failure.
// When it fires it actively closes tracked resources (bounded by an exit
// deadline) before force-exiting non-zero, instead of orphaning them.
const REGISTRATION_BACKSTOP_MS = 600_000;
const EXIT_DEADLINE_MS = 30_000;

function deadlineMsFromEnv(name, fallback) {
  const raw = process.env[name];
  if (raw === undefined || raw === '') return fallback;
  const value = Number(raw);
  return Number.isSafeInteger(value) && value >= 1 && value <= 600_000 ? value : fallback;
}

// Live (never-released) receipt ids per canonical ledger directory, or per
// scope when no ledger is configured. Cross-process claims live outside the
// ledger root (keyed by the canonical ledger path hash) because ledger readers
// and the CI gate expect root entries to be <id>.json receipts; keeping them in
// a hidden root subdirectory would also trip readers that parse every entry.
// Claim filenames hash the lowercase id so case variants collide even on a
// case-sensitive filesystem. Claims are removed only after released persists:
// unconfirmed and retained ids stay reserved, and a crashed process's leftover
// claim fails safe rather than risking PID-reuse reaping on a live resource.
const activeIdsByLedger = new Map();
const DOS_DEVICE_ID = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])$/i;
const CLAIMS_ROOT = path.join(os.tmpdir(), 'pinvou-fixture-claims');

function acquireClaim(ledger, id, idKey, owner) {
  const directory = path.join(CLAIMS_ROOT, createHash('sha256').update(ledger).digest('hex'));
  const claim = path.join(directory, `${createHash('sha256').update(idKey).digest('hex')}.claim`);
  // Retrying ENOENT covers a concurrent last-claim release removing the empty
  // per-ledger directory between mkdirSync and openSync — including between
  // mkdirSync and the lstatSync below, where the same interleaving used to
  // escape the retry and fail the registration outright (review P2).
  for (let attempt = 0; attempt < 4; attempt += 1) {
    fs.mkdirSync(directory, { recursive: true, mode: 0o700 });
    let info;
    try {
      info = fs.lstatSync(directory);
    } catch (error) {
      if (error?.code === 'ENOENT' && attempt < 3) continue;
      throw error;
    }
    if (!info.isDirectory() || info.isSymbolicLink()) throw new Error(`fixture claim directory is not a plain directory: ${directory}`);
    let descriptor;
    try {
      descriptor = fs.openSync(claim, 'wx', 0o600);
    } catch (error) {
      if (error?.code === 'EEXIST') throw new Error(`duplicate active fixture id: ${id}`, { cause: error });
      if (error?.code === 'ENOENT' && attempt < 3) continue;
      throw error;
    }
    try {
      fs.writeFileSync(descriptor, JSON.stringify({ owner, pid: process.pid }));
      fs.closeSync(descriptor);
    } catch (error) {
      try { fs.closeSync(descriptor); } catch { /* already closed */ }
      try { fs.rmSync(claim, { force: true }); } catch { /* keep original write failure */ }
      throw error;
    }
    return { directory, path: claim };
  }
}

// Test resources only. Download/build caches never belong to this scope.
export class FixtureScope {
  #resources = [];
  #closing;
  #backstop;
  constructor({ ledger } = {}) {
    if (ledger === undefined || ledger === '') {
      this.ledger = undefined;
    } else {
      if (typeof ledger !== 'string' || !path.isAbsolute(ledger)) {
        throw new Error(`PINVOU_CI_RESOURCE_LEDGER must be an absolute directory path: ${String(ledger)}`);
      }
      try {
        fs.mkdirSync(ledger, { recursive: true });
        const canonical = fs.realpathSync(ledger);
        if (!fs.statSync(canonical).isDirectory()) throw new Error('not a directory');
        this.ledger = canonical;
      } catch (error) {
        throw new Error(`PINVOU_CI_RESOURCE_LEDGER could not be resolved to a directory (${ledger}): ${error.message}`, { cause: error });
      }
    }
  }
  register({ kind, id = randomUUID(), close, verify = async () => true, remove = async () => {}, closeTimeoutMs = DEFAULT_CLOSE_TIMEOUT_MS }) {
    if (this.#closing) throw new Error('fixture scope is already closing');
    if (typeof id !== 'string' || typeof kind !== 'string' || !/^[a-zA-Z0-9_-]{1,80}$/.test(id) || DOS_DEVICE_ID.test(id) || !/^[a-z][a-z0-9-]{0,40}$/.test(kind) || typeof close !== 'function'
      || !Number.isSafeInteger(closeTimeoutMs) || closeTimeoutMs < 1 || closeTimeoutMs > MAX_CLOSE_TIMEOUT_MS) {
      throw new Error('invalid fixture resource registration');
    }
    const idKey = id.toLowerCase();
    const ledgerKey = this.ledger ? (process.platform === 'win32' ? this.ledger.toLowerCase() : this.ledger) : this;
    let activeIds = activeIdsByLedger.get(ledgerKey);
    if (!activeIds) {
      activeIds = new Set();
      activeIdsByLedger.set(ledgerKey, activeIds);
    }
    if (activeIds.has(idKey)) throw new Error(`duplicate active fixture id: ${id}`);
    activeIds.add(idKey);
    const owner = randomUUID();
    let claimHandle;
    const releaseId = () => {
      if (claimHandle) {
        try { fs.rmSync(claimHandle.path, { force: true }); } catch (error) { console.error(`fixture claim cleanup failed for ${id}: ${error.message}`); }
        try { fs.rmdirSync(claimHandle.directory); } catch { /* another claim is live or directory already removed */ }
        claimHandle = undefined;
      }
      activeIds.delete(idKey);
      if (!activeIds.size) activeIdsByLedger.delete(ledgerKey);
    };
    const resource = { schema: 1, kind, id, state: 'registered', close, verify, remove };
    const record = () => {
      if (!this.ledger) return;
      const directory = fs.lstatSync(this.ledger);
      if (!directory.isDirectory() || directory.isSymbolicLink()) throw new Error('fixture ledger is not an owned directory');
      const target = path.join(this.ledger, `${id}.json`);
      const existingInfo = fs.lstatSync(target, { throwIfNoEntry: false });
      if (existingInfo) {
        if (existingInfo.isSymbolicLink() || !existingInfo.isFile()) throw new Error(`fixture receipt target is not a plain file: ${target}`);
        let existing;
        try { existing = JSON.parse(fs.readFileSync(target, 'utf8')); } catch (error) {
          throw new Error(`fixture receipt could not be parsed before overwrite: ${target}`, { cause: error });
        }
        // Only initial registration may replace a completed released receipt;
        // an unreleased receipt belonging to another owner is never clobbered.
        if (existing?.owner !== owner && !(resource.state === 'registered' && existing?.state === 'released')) {
          throw new Error(`fixture receipt owner mismatch for id: ${id}`);
        }
      }
      const temporary = `${target}.${randomUUID()}.tmp`;
      try {
        fs.writeFileSync(temporary, JSON.stringify({ schema: 1, kind, id, state: resource.state, pid: process.pid, owner }), { flag: 'wx' });
        fs.renameSync(temporary, target);
      } catch (error) {
        try { fs.rmSync(temporary, { force: true }); } catch { /* keep original receipt failure */ }
        throw error;
      }
    };
    try {
      if (this.ledger) claimHandle = acquireClaim(this.ledger, id, idKey, owner);
      record();
    } catch (error) {
      releaseId();
      throw error;
    }
    let closing;
    let removing;
    const closeOnly = () => closing ||= (async () => {
      try {
        let timer;
        try {
          await Promise.race([Promise.resolve().then(close), new Promise((resolve, reject) => {
            timer = setTimeout(() => reject(new Error(`fixture ${kind} close deadline exceeded`)), closeTimeoutMs);
          })]);
        } finally { clearTimeout(timer); }
        // verify sits outside the close race above: a hung verify would park
        // closeOnly forever on a plain in-test close (nothing bounds this path
        // except the stop()-level watchdogs, which do not exist there).
        // Confirmations get the same budget as the close itself - an
        // unconfirmed shutdown is the same failure class, just a later phase.
        try {
          await Promise.race([Promise.resolve(verify()).then((confirmed) => {
            if (!confirmed) throw new Error(`fixture ${kind} shutdown was not confirmed`);
          }), new Promise((resolve, reject) => {
            timer = setTimeout(() => reject(new Error(`fixture ${kind} shutdown verification deadline exceeded`)), closeTimeoutMs);
          })]);
        } finally { clearTimeout(timer); }
        resource.state = 'closed';
        try {
          record();
        } catch (receiptError) {
          // The close and its verification are already confirmed: a receipt
          // persistence failure is reported on its own channel and must not
          // demote the confirmed shutdown — demoting it would also skip the
          // safe removal that follows (review P2). The removal phase still
          // fails loudly if its own receipt cannot be written.
          console.error(`fixture ${kind} ${id} closed and verified, but its receipt write failed: ${receiptError?.message}`);
        }
      } catch (error) {
        resource.state = 'unconfirmed';
        try { record(); } catch (receiptError) {
          throw new AggregateError([error, receiptError], 'fixture close and receipt recording failed', { cause: receiptError });
        }
        throw error;
      }
    })();
    const destroy = () => removing ||= (async () => {
      await closeOnly();
      let outcome;
      try {
        outcome = await remove();
      } catch (error) {
        resource.state = 'unconfirmed';
        try { record(); } catch (receiptError) {
          const causes = receiptError === error ? [error] : [error, receiptError];
          throw new AggregateError(causes, 'fixture removal and receipt recording failed', { cause: receiptError });
        }
        throw error;
      }
      // remove() already ran to completion: a receipt write failure afterwards
      // must not demote state to unconfirmed or re-attempt removal. The
      // memoised removing promise keeps later release()/close() calls from
      // running remove() a second time while still surfacing the failure.
      if (outcome === 'retained') {
        // A removal helper that deliberately kept its resource (identity
        // could not be re-verified) must not be filed as released: the
        // durable receipt distinguishes retained from fully released so
        // the operator sees what is still on disk (review P2).
        resource.state = 'retained';
      } else {
        resource.state = 'released';
      }
      try {
        record();
      } catch (receiptError) {
        // Failed released persistence keeps the ID and claim reserved rather
        // than freeing an id whose durable receipt still says closed/registered.
        throw new AggregateError([receiptError], outcome === 'retained'
          ? 'fixture retained but receipt recording failed'
          : 'fixture removed but receipt recording failed', { cause: receiptError });
      }
      if (outcome !== 'retained') releaseId();
    })();
    const release = async () => { await closeOnly(); await destroy(); };
    this.#resources.push({ kind, id, closeOnly, destroy });
    // The exit/signal deadlines below can only arm once beforeExit fires, and
    // beforeExit cannot fire while a leaked ref'd handle (an un-destroyed
    // server, a wedged child) keeps the event loop busy - exactly the failure
    // shape that turns one red test into a silent, unattributable runner hang.
    // This backstop is armed unref'd at registration time and only fires when
    // the process is STILL alive with the scope never closed and never
    // closing: a clean run drains, hits beforeExit, and exits long before it;
    // a hung run degrades to a loud forced exit carrying the resource
    // receipts instead. close() is idempotent and never clears the registry,
    // so #closing is the only live signal that a finished scope must stay
    // exempt - without it a healthy file running long past its closes would
    // be force-exited mid-run with a misleading receipt dump.
    this.#backstop ||= setTimeout(() => {
      if (stopping || this.#closing || !this.#resources.length) return;
      console.error('fixture registration backstop exceeded: the process is still alive with the scope never closed (a leaked ref\'d handle keeps the event loop busy so beforeExit cannot fire); resource receipts retained:');
      for (const resource of this.#resources) console.error(`  - ${resource.kind} ${resource.id}`);
      console.error('actively tearing down tracked fixture resources before force-exiting non-zero; any untracked leaking handle is left to the hard exit deadline');
      const teardownDeadline = setTimeout(() => {
        console.error('fixture registration backstop teardown deadline exceeded; unfinished resource receipts retained');
        for (const resource of this.#resources) console.error(`  - ${resource.kind} ${resource.id}`);
        process.exit(process.exitCode || 1);
      }, deadlineMsFromEnv('PINVOU_FIXTURE_EXIT_TIMEOUT_MS', EXIT_DEADLINE_MS));
      Promise.resolve(this.close()).then(
        () => { clearTimeout(teardownDeadline); process.exit(process.exitCode || 1); },
        (error) => {
          clearTimeout(teardownDeadline);
          console.error(error);
          process.exit(process.exitCode || 1);
        },
      );
    }, deadlineMsFromEnv('PINVOU_FIXTURE_BACKSTOP_TIMEOUT_MS', REGISTRATION_BACKSTOP_MS));
    this.#backstop.unref();
    return release;
  }
  close() {
    return this.#closing ||= (async () => {
      const failures = [];
      const unconfirmedClose = new Set();
      const ordered = [...this.#resources].reverse();
      for (const resource of ordered) {
        try { await resource.closeOnly(); } catch (error) {
          // A later resource can stall until the signal watchdog exits. Keep
          // this failure visible now, before the final aggregate is available.
          console.error(error);
          failures.push(error);
          unconfirmedClose.add(resource);
        }
      }
      // Only a confirmed close authorizes remove(). Still retire every healthy
      // sibling before rejecting so one bad close cannot strand released
      // resources behind intermediate "closed" receipts.
      for (const resource of ordered) {
        if (unconfirmedClose.has(resource)) continue;
        try { await resource.destroy(); } catch (error) {
          console.error(error);
          failures.push(error);
        }
      }
      if (failures.length) throw new AggregateError(failures, 'fixture scope did not become clean');
    })();
  }
  // Synchronous diagnostics for the loud-exit paths below: exit cannot await
  // teardown, and the force-exit deadlines fire while closes are still in
  // flight, so both need the plain registry view.
  receipts() {
    return this.#resources.map((resource) => `${resource.kind} ${resource.id}`);
  }
  closeStarted() {
    return this.#closing !== undefined;
  }
}

// Test-only environment contract (set by the CI frontend-test job, see
// .github/workflows/pr-check.yml): PINVOU_CI_RESOURCE_LEDGER is the directory
// the shared scope files its durable lifecycle receipts into, and
// PINVOU_CI_FIXTURE_ROOT redirects ownedDirectory() bases below. Both stay
// inert when unset, so local runs write nothing; when set, receipt production
// is pinned by tests (fixture_scope.test.mjs) and by the CI job's non-empty
// ledger check after the suite.
export const fixtureScope = new FixtureScope({ ledger: process.env.PINVOU_CI_RESOURCE_LEDGER });

// Shared owned-directory retirement options. Windows file handles (Defender,
// indexer, chrome profile drains) can hold a just-written fixture dir briefly;
// retry instead of failing the whole scope close with EBUSY/EPERM.
export const OWNED_DIRECTORY_REMOVAL = Object.freeze({ recursive: true, force: true, maxRetries: 5, retryDelay: 100 });

// Windows file locks (Defender, indexer, chrome profile drains) can hold the
// sentinel file for a moment; that is not an identity change. ENOENT is the
// inode-reuse replacement shape and must never be tolerated: with matching
// dev/ino, a missing sentinel means the directory content is not ours.
const TRANSIENT_SENTINEL_CODES = new Set(['EBUSY', 'EPERM', 'EACCES']);
const SENTINEL_READ_ATTEMPTS = 5;
const SENTINEL_RETRY_DELAY_MS = 100;

const sleepSync = ms => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);

export function ownedDirectory(label, { readFile = p => fs.readFileSync(p, 'utf8') } = {}) {
  if (typeof label !== 'string' || !/^[a-zA-Z0-9][a-zA-Z0-9-]{0,40}$/.test(label)) {
    throw new Error(`invalid ownedDirectory label: ${String(label)}`);
  }
  const configured = process.env.PINVOU_CI_FIXTURE_ROOT;
  const base = configured || os.tmpdir();
  if (configured) {
    // An operator-set root is used verbatim as a filesystem base. Reject
    // anything that could redirect fixtures (relative path, symbolic link)
    // and name the variable in every failure so CI misconfiguration is
    // diagnosable instead of surfacing as a bare ENOENT from mkdtempSync.
    const reject = reason => {
      throw new Error(`PINVOU_CI_FIXTURE_ROOT ${reason}: ${configured}`);
    };
    if (!path.isAbsolute(configured)) reject('must be an absolute path');
    let info;
    try { info = fs.lstatSync(configured, { throwIfNoEntry: false }); }
    catch (error) {
      throw new Error(`PINVOU_CI_FIXTURE_ROOT could not be inspected (${configured}): ${error.message}`, { cause: error });
    }
    if (!info) reject('is not an existing directory');
    if (!info.isDirectory() || info.isSymbolicLink()) reject('must be an existing directory, not a symbolic link');
  }
  const prefix = path.join(base, `pinvou-${label}-`);
  if (path.resolve(path.dirname(prefix)) !== path.resolve(base)) {
    throw new Error(`ownedDirectory candidate escaped its base directory: ${label}`);
  }
  let root;
  try {
    root = fs.mkdtempSync(prefix);
    if (path.resolve(path.dirname(root)) !== path.resolve(base)) throw new Error(`fixture directory escaped base: ${root}`);
  }
  catch (error) {
    const message = configured
      ? `PINVOU_CI_FIXTURE_ROOT could not create a fixture directory under ${configured}: ${error.message}`
      : `could not create a fixture directory under ${base} (PINVOU_CI_FIXTURE_ROOT is not set): ${error.message}`;
    throw new Error(message, { cause: error });
  }
  // dev/ino alone cannot prove identity on Linux: ext4 reuses the freed inode
  // for an immediately recreated directory, so a replaced path passes the
  // numeric comparison and the guard would remove a directory it does not
  // own. A creation-time sentinel file pins content the replacement cannot
  // inherit; the numeric check stays as a second layer (cheap, and catches
  // cross-device swaps the sentinel would also see).
  const token = randomUUID();
  const sentinelPath = path.join(root, '.pinvou-owned-sentinel');
  fs.writeFileSync(sentinelPath, token);

  const identity = fs.lstatSync(root, { bigint: true });
  return {
    path: root,
    remove() {
      // An already-retired directory is a no-op: retirement is idempotent, so a
      // second remove() (or an externally removed path) must not throw ENOENT
      // from the identity guard below.
      const current = fs.lstatSync(root, { bigint: true, throwIfNoEntry: false });
      if (current === undefined) return;
      if (!current.isDirectory() || current.isSymbolicLink() || current.dev !== identity.dev || current.ino !== identity.ino) {
        throw new Error('owned fixture directory identity changed');
      }
      let sentinelToken;
      let verified = false;
      let lastTransient;
      for (let attempt = 0; attempt < SENTINEL_READ_ATTEMPTS; attempt += 1) {
        try {
          sentinelToken = readFile(sentinelPath);
          verified = true;
          break;
        } catch (error) {
          // Same dev/ino but no sentinel: the directory was replaced (the
          // inode was reused for a fresh directory on ext4-style filesystems).
          if (error?.code === 'ENOENT') throw new Error('owned fixture directory identity changed', { cause: error });
          if (!TRANSIENT_SENTINEL_CODES.has(error?.code)) throw error;
          lastTransient = error;
          if (attempt + 1 < SENTINEL_READ_ATTEMPTS) sleepSync(SENTINEL_RETRY_DELAY_MS);
        }
      }
      if (!verified) {
        // Deleting a directory whose identity could not be re-verified is
        // exactly what this guard exists to prevent, so a persistent transient
        // leaves the files in place and stays visible instead of failing the
        // whole scope close for an environmental hiccup. The caller learns the
        // directory was kept so the durable receipt can distinguish retained
        // from fully released (review P2).
        console.error(`owned fixture directory ${label} left in place: sentinel read stayed ${lastTransient?.code} after ${SENTINEL_READ_ATTEMPTS} attempts`);
        return 'retained';
      }
      if (sentinelToken !== token) {
        throw new Error('owned fixture directory identity changed');
      }
      // force only tolerates an already-gone path; the identity guard above
      // still refuses anything unexpected.
      fs.rmSync(root, OWNED_DIRECTORY_REMOVAL);
      return 'removed';
    },
  };
}

// The supervisor handles killed processes. These hooks cover cooperative
// cancellation and ordinary completion without replacing the primary failure.
let stopping;
let signalDeadline;
let exitDeadline;
// Vite's own SIGTERM callback awaits server.close() before calling process.exit.
// During shared shutdown it must join the whole scope, not only its own lease.
export function pendingFixtureShutdown() { return stopping; }
function printResourceReceipts(header) {
  const receipts = fixtureScope.receipts();
  if (!receipts.length) return;
  console.error(`${header}:`);
  for (const receipt of receipts) console.error(`  - ${receipt}`);
}
async function stop(signal) {
  const deadlineMs = deadlineMsFromEnv('PINVOU_FIXTURE_EXIT_TIMEOUT_MS', EXIT_DEADLINE_MS);
  if (signal && !signalDeadline) {
    signalDeadline = setTimeout(() => {
      console.error('fixture signal cleanup deadline exceeded; unfinished resource receipts retained');
      printResourceReceipts('unfinished fixture resources');
      process.exit(process.exitCode || 1);
    }, deadlineMs);
  }
  // beforeExit runs whenever the loop drains - on green and red files alike:
  // the runner keeps the loop ref'd while tests run, so a failing file still
  // drains and reaches it. Only a process-exit race can skip it (a force
  // exit does not emit beforeExit; the exit listener below covers receipts
  // for that shape). This path needs its own bound (N stuck resources would
  // otherwise cost N deadlines). A rejected close stays stderr-only when the
  // loop drains normally (the reported results carry the verdict), but this
  // deadline firing means cleanup stalled and did NOT complete: exiting 0
  // there turns a hung setup/teardown with zero tests into a false green.
  if (!signal && !exitDeadline) {
    exitDeadline = setTimeout(() => {
      console.error('fixture exit cleanup deadline exceeded; unfinished resource receipts retained');
      printResourceReceipts('unfinished fixture resources');
      process.exit(process.exitCode || 1);
    }, deadlineMs);
  }
  let closeFailed = false;
  stopping ||= fixtureScope.close().catch(error => {
    console.error(error);
    // A cleanup failure at ordinary completion stays evidence on stderr: the
    // reported results already carry the verdict, and a smoke that tolerates a
    // launch failure must keep its own exit contract.
    if (signal) process.exitCode = process.exitCode || 1;
    closeFailed = true;
  });
  await stopping;
  if (!signal) {
    clearTimeout(exitDeadline);
    if (closeFailed) {
      // A failed close can leave ref'd handles alive (a wedged child, an
      // un-destroyed server). beforeExit has already fired and cannot run
      // again, so re-arm the deadline unref'd: a clean loop still exits
      // immediately, a leaked handle is force-exited with its receipts
      // retained instead of hanging the runner past its reported verdict.
      exitDeadline = setTimeout(() => {
        console.error('fixture exit cleanup deadline exceeded; unfinished resource receipts retained');
        printResourceReceipts('unfinished fixture resources');
        process.exit(process.exitCode || 1);
      }, deadlineMs);
      exitDeadline.unref();
    }
  }
  if (signal) {
    clearTimeout(signalDeadline);
    // exitCode alone cannot stop a listener left alive by a failed close.
    // A nonzero primary failure and unfinished receipts remain authoritative;
    // only the owning supervisor may retire any surviving child processes.
    process.exit(process.exitCode || (signal === 'SIGINT' ? 130 : 143));
  }
}
process.once('beforeExit', () => stop());
// The cleanup contract rides on beforeExit, which fires whenever the loop
// drains - including on red files. But every force-exit path skips it: the
// exit/signal deadlines below, a leaked ref'd handle that makes a runner give
// up on the file, or an embedder calling process.exit directly. Exit cannot
// await teardown, but the leak must stay loud: an unclosed scope here means
// registered resources were never torn down and their temp state may have
// leaked.
process.on('exit', () => {
  if (stopping || fixtureScope.closeStarted() || !fixtureScope.receipts().length) return;
  printResourceReceipts('fixture scope was never closed at exit: the process was force-exited before its beforeExit cleanup, so these resources were not torn down');
});
// Keep listeners present throughout async cleanup. Dependencies such as
// signal-exit re-send the OS signal if they appear to be its sole listener.
// stop() still shares one close promise and never resets the deadline.
process.on('SIGINT', () => stop('SIGINT'));
process.on('SIGTERM', () => stop('SIGTERM'));
