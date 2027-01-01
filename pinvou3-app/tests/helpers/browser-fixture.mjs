import { fixtureScope, ownedDirectory } from './fixture-scope.mjs';
import { confirmedChildStopper } from './browser-wrapper-fixture-cleanup.mjs';
import { observeBrowser } from './browser-diagnostics.mjs';


export async function launchBrowser(launchNative, options = {}, { scope = fixtureScope, createDirectory = ownedDirectory } = {}) {
  const directory = options.userDataDir ? null : createDirectory('chrome');
  let browser;
  let stop;
  let release;
  let diagnostics;
  // Retention is for an unconfirmed LIVE resource. A launch that never
  // returned a child lifecycle handle owns nothing to confirm, so its private
  // profile must still be retired instead of leaking a pinvou-chrome-* dir.
  // A rejected launch may already have spawned a child without returning its
  // handle; only the outer process supervisor can retire that child scope.
  let handleObtained = false;
  // A launch that resolved but returned no process handle cannot be stopped
  // through the confirmed-child path. Best-effort the library's own close():
  // if it succeeds nothing is left running and the profile is retired; if it
  // fails a browser may still be alive, and deleting its userDataDir under a
  // running Chrome is worse than leaking it — retain the directory (warned)
  // for the outer process supervisor or the OS temp sweep.
  let childHandleMissing = false;
  // Teardown can start while the native launch is still pending (SIGTERM or a
  // draining loop between registration and the handle). The close below joins
  // the settlement first — bounded by the scope's close budget — so a late
  // handle is stopped before any release is reported, instead of the early
  // return certifying a shutdown that never happened (round-16 review P2).
  // The holder keeps registration strictly before launch start: the promise
  // is created only after register() succeeded.
  const launchSettlement = {};
  try { release = scope.register({
    kind: 'browser',
    close: async () => {
      // A pending launch resolves (stop the late handle), rejects (nothing to
      // stop), or stays pending until the close deadline fires (the scope
      // files unconfirmed, never released over an unverified shutdown). The
      // rejection itself is always owned by the caller path below, so close
      // only consumes the settlement outcome.
      await launchSettlement.promise?.catch(() => {});
      if (!handleObtained) return;
      // Capture before native close destroys the page; diagnostics may not
      // replace a test failure or prevent mandatory child retirement.
      try { await diagnostics?.close(); } catch { /* best-effort evidence only */ }
      await stop();
    },
    verify: async () => !handleObtained || !browser?.connected,
    remove: () => {
      if (childHandleMissing) {
        console.warn('Browser fixture could not close a handle-less browser; retaining the profile directory for the outer supervisor to retire');
        return 'retained';
      }
      return directory?.remove();
    },
  }); } catch (primary) {
    try { directory?.remove(); } catch (cleanup) {
      throw new AggregateError([primary, cleanup], 'Browser fixture registration and directory retirement failed', { cause: cleanup });
    }
    throw primary;
  }
  // Created synchronously right after register, so any close already sees the
  // settlement promise. Its rejection is always handled: the await below is
  // attached before this function first yields.
  launchSettlement.promise = (async () => {
    browser = await launchNative({ ...options, ...(directory ? { userDataDir: directory.path } : {}) });
    const nativeClose = browser.close.bind(browser);
    const child = browser.process();
    if (!child) {
      childHandleMissing = true;
      try {
        await browser.close();
        childHandleMissing = false;
      } catch (closeError) {
        console.error('Browser fixture could not close a handle-less browser; retaining its profile directory', closeError);
      }
      throw new Error('fixture browser process handle is unavailable');
    }
    // Every owned handle needs an observed close, even after exit.
    // exitCode/nativeClose cannot prove stdio retirement; a missed
    // acknowledgement or unobserved historical close fails closed.
    stop = confirmedChildStopper(child, nativeClose);
    handleObtained = true;
    try { diagnostics = observeBrowser(browser); } catch { /* preserve native launch/cleanup behavior */ }
    browser.close = release;
    return browser;
  })();
  try {
    browser = await launchSettlement.promise;
    return browser;
  } catch (primary) {
    try { await release(); } catch (cleanup) { console.error('Browser fixture cleanup failed', cleanup); }
    throw primary;
  }
}
