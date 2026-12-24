import { readFileSync } from 'node:fs';

// A Windows cancel/claim rename may deny opening the old filename before it
// disappears. It is not an acknowledged request and must not be dispatched.
// EACCES is the same documented Windows/Defender transient as EPERM/EBUSY:
// tolerate it here exactly as the host fixture's own poll does.
export function readPendingHostRequest(file, read = readFileSync) {
  try {
    return read(file, 'utf8');
  } catch (error) {
    if (['ENOENT', 'EPERM', 'EACCES', 'EBUSY'].includes(error?.code)) return null;
    throw error;
  }
}

// Observe close from spawn time: an exit signal, or a resolved stop callback,
// does not prove that the process and its stdio have actually closed.
export function confirmedChildStopper(child, stop, { graceMs = 5_000, closeMs = 10_000 } = {}) {
  let closed = false;
  let resolveClosed;
  const closing = new Promise(resolve => { resolveClosed = resolve; });
  child.once('close', () => { closed = true; resolveClosed(); });
  return async () => {
    if (closed) return;
    let timer;
    try {
      await Promise.race([
        (async () => {
          await stop(child, graceMs);
          await closing;
        })(),
        new Promise((resolve, reject) => {
          timer = setTimeout(() => {
            try {
              // Under load the `close` event can trail process exit by more than
              // closeMs, which used to fail a fully green smoke. An exited
              // process cannot leak a profile or hold a port, so probe before
              // declaring the child unconfirmed. EPERM/other probe errors must
              // reject this promise, never escape the timer as uncaughtException.
              if (child.pid && confirmedProcessExited(child.pid)) { resolve(); return; }
              reject(new Error('owned browser wrapper close was not confirmed'));
            } catch (error) {
              reject(error);
            }
          }, closeMs);
        }),
      ]);
    } finally {
      clearTimeout(timer);
    }
  };
}

export function confirmedProcessExited(pid, probe = process.kill) {
  try {
    probe(pid, 0);
    return false;
  } catch (error) {
    if (error?.code === 'ESRCH') return true;
    throw error;
  }
}

// closeHost must first stop its poller, then may report its recorded failure.
// Preserve that failure while still closing every owned child and server.
export async function cleanupBrowserFixture({ closeHost, stopChildren, closeServer, removeFiles, primaryErrors = [] }) {
  const errors = [];
  const attempt = async cleanup => {
    try { await cleanup(); return true; }
    catch (error) { errors.push(error); return false; }
  };
  await attempt(closeHost);
  let childrenStopped = true;
  for (const stop of stopChildren) {
    if (!await attempt(stop)) childrenStopped = false;
  }
  const serverClosed = await attempt(closeServer);
  if (childrenStopped && serverClosed) await attempt(removeFiles);
  if (errors.length) throw new AggregateError(
    [...primaryErrors, ...errors],
    primaryErrors.length ? 'browser fixture execution and cleanup failed' : 'browser fixture cleanup failed',
  );
}
