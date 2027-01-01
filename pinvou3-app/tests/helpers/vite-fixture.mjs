import { createServer as createViteServer, parse } from 'vite';
import { fixtureScope, ownedDirectory, pendingFixtureShutdown } from './fixture-scope.mjs';

// Dev-server compilation is fixture setup, not a page-action deadline. Walk
// each requested static import graph in this server's private optimizer before the first
// browser case; callers still navigate/assert with their original short budget.
// Callers own the server and must close it in finally, including setup failure.
export async function prepareFixtureModules(server, entries, { timeoutMs = 30_000 } = {}) {
  if (!Array.isArray(entries) || entries.length === 0 || entries.some(entry =>
    typeof entry !== 'string' || !entry.startsWith('/') || entry.startsWith('//') ||
    entry.includes('..') || /[?#\\]/u.test(entry))) {
    throw new TypeError('fixture module entries must be explicit root-relative paths');
  }
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 30_000) {
    throw new RangeError('fixture module setup budget must be between 1 and 30000ms');
  }
  const environment = server.environments.client;
  const optimizer = environment.depsOptimizer;
  const deadline = performance.now() + timeoutMs;
  const expired = () => {
    if (performance.now() >= deadline) throw new Error('fixture module setup budget exceeded');
  };
  // Parse transformed JavaScript using Vite's own public parser. This follows
  // imports and re-exports without executing modules or eagerly loading lazy
  // import() branches. Cycles and shared dependencies are visited once per
  // optimizer generation, including Vite's injected client dependencies.
  const walk = async (url, seen) => {
    expired();
    if (seen.has(url)) return;
    seen.add(url);
    const result = await environment.transformRequest(url);
    if (!result) throw new Error('fixture entry did not produce a module');
    const parsed = await parse('fixture-module.js', result.code, { sourceType: 'module' });
    if (parsed.errors.length) throw new Error(`fixture module parsing failed: ${url}`);
    for (const statement of parsed.program.body) {
      if (!['ImportDeclaration', 'ExportNamedDeclaration', 'ExportAllDeclaration'].includes(statement.type)
          || typeof statement.source?.value !== 'string') continue;
      const base = new URL(url, 'http://vite-fixture.invalid');
      const dependency = new URL(statement.source.value, base);
      // External/data modules are not fetched by fixture preparation.
      if (dependency.origin !== base.origin) continue;
      await walk(dependency.pathname + dependency.search, seen);
    }
  };
  let timer;
  const work = (async () => {
    await optimizer?.scanProcessing;
    let generation;
    do {
      expired();
      generation = optimizer?.metadata.browserHash;
      const seen = new Set();
      for (const entry of entries) await walk(entry, seen);
      // Vite's idle promise settles only for its FIRST crawl. Keep it for
      // initial optimizer coordination; the explicit walk is the barrier
      // for later fixture entries after server.listen()/browser launch.
      await environment.waitForRequestsIdle();
      await optimizer?.scanProcessing;
      await Promise.all(Object.values(optimizer?.metadata.discovered || {})
        .map(dependency => dependency.processing));
      // A prebundle may invalidate URLs while preparing a late entry.
      // Follow its final generation under the same single setup deadline.
    } while (generation !== optimizer?.metadata.browserHash);
  })();
  // Belt and braces, not a crash guard: Promise.race below attaches its
  // handlers to every participant in the same tick, so there is no
  // unhandled-rejection window and the loser's late rejection is consumed by
  // the race. This catch only marks that consumption explicitly; it cannot
  // (and need not) stop delivery to any handler attached to `work` later,
  // because `work` has no other consumers.
  work.catch(() => {});
  try {
    await Promise.race([
      work,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error('fixture module setup budget exceeded')), timeoutMs);
      }),
    ]);
  } finally { clearTimeout(timer); }
}


// Dev-server startup is bounded so a plugin hook (e.g. a configureServer that
// never settles) fails loudly instead of parking module evaluation until
// beforeExit cleanup stalls. Normal Vite startup takes well under 5s.
export const DEFAULT_VITE_SETUP_TIMEOUT_MS = 30_000;
const MAX_VITE_SETUP_TIMEOUT_MS = 600_000;

function resolveSetupTimeoutMs(setupTimeoutMs) {
  const fromEnv = process.env.PINVOU_VITE_SETUP_TIMEOUT_MS;
  const candidate = setupTimeoutMs ?? (fromEnv === undefined || fromEnv === '' ? undefined : Number(fromEnv));
  if (candidate === undefined) return DEFAULT_VITE_SETUP_TIMEOUT_MS;
  if (!Number.isSafeInteger(candidate) || candidate < 1 || candidate > MAX_VITE_SETUP_TIMEOUT_MS) {
    throw new RangeError(`Vite fixture setupTimeoutMs must be an integer between 1 and ${MAX_VITE_SETUP_TIMEOUT_MS}`);
  }
  return candidate;
}

// Optimizer output is private and HMR updates are disabled. Browser fixtures
// still load @vite/client, so keep its WebSocket on the owned HTTP listener.
// SSR-only middleware fixtures have no HTTP listener: disable WS there rather
// than opening Vite's shared default port 24678.
// Accepts `setupTimeoutMs` (1..600000 ms, default 30_000; env fallback
// PINVOU_VITE_SETUP_TIMEOUT_MS) alongside Vite inline config keys.
export async function createServer({ setupTimeoutMs, ...config } = {}) {
  const setupTimeout = resolveSetupTimeoutMs(setupTimeoutMs);
  const directory = ownedDirectory('vite');
  let server;
  let nativeClose;
  let setupFailed = false;
  // True once the fixture's HTTP listener actually emitted 'listening'. A
  // plugin hook can call server.listen() itself while setup is still pending,
  // so a setup that ultimately rejects may still have bound a real port.
  // This flag distinguishes a known never-started setup from a rejection
  // that reached listening independently of the caller deadline (review
  // round 37).
  let reachedListening = false;
  // True once the caller-side deadline rejected the race while
  // createViteServer was still pending. A timeout is not a definitive setup
  // rejection: the native server may still be starting (a configureServer
  // hook can even already be listening), so a timed-out setup never confirms
  // a release by itself.
  let setupTimedOut = false;
  // True only after a late-materialised native server's close() resolved.
  // Until then no shutdown is confirmable, so the receipt stays non-released
  // and the owned cacheDir is retained — a late close failure must not
  // promote either.
  let lateClosedConfirmed = false;
  // Teardown can begin while createViteServer is still unsettled. Until it
  // settles there is no way to know whether a native server exists, so no
  // shutdown may be confirmed and the owned cacheDir must survive.
  let settled = false;
  let closeRequested = false;
  let markSettled;
  const setupSettled = new Promise(resolve => { markSettled = resolve; });
  const settle = () => { settled = true; markSettled(); };
  let nativeClosing;
  // Memoised so a scope close that is still waiting and the post-settlement
  // drain below can never close the same native server twice.
  const closeNative = () => nativeClosing ||= (async () => { if (nativeClose) await nativeClose(); })();
  let release;
  try { release = fixtureScope.register({
    kind: 'vite',
    // Wait for setup to settle before deciding what to close. Confirming here
    // instead would file a released receipt for a server that may still be
    // starting, delete the cacheDir underneath it, and memoise release() so a
    // later server.close() never reaches the native server.
    close: async () => { closeRequested = true; await setupSettled; await closeNative(); },
    verify: async () => {
      // An unsettled setup can still start a server, so it is never confirmable.
      if (!settled) return false;
      // A timed-out setup is not a definitive rejection (see setupTimedOut):
      // it is confirmable only through the late server's actual shutdown,
      // never through `server`, which the race never populated, and never
      // through a late setup rejection — Vite unwinds a rejected start by
      // attempting server.close() internally, swallowing a failing closeServer
      // hook, and rethrowing only the setup error, so a rejection after the
      // deadline proves nothing about whether a shutdown succeeded. The
      // deadline check must therefore precede the pre-start shortcut below
      // (review round 33).
      if (setupTimedOut) return lateClosedConfirmed;
      // A definitively failed setup is a known never-started release only
      // when nothing ever listened (review round 37): the deadline is not
      // what makes the release safe, the absence of a bound listener is.
      // Retention is for unconfirmed LIVE servers, not for never-started
      // ones (a poisoned verify here leaked the cacheDir and filed a
      // misleading unconfirmed receipt per failure).
      if (setupFailed && !reachedListening) return true;
      // A setup that rejected after its listener already bound a port is not
      // a never-started release: Vite's unwind attempts server.close()
      // internally, swallows a failing closeServer hook, and rethrows only
      // the setup error (locked Vite 8.4.2 dist/node/chunks/node.js
      // 26021-26043), so this path can never produce affirmative close
      // evidence — nativeClose stays unbound because the server object is
      // never surfaced. Without that evidence the shutdown stays unconfirmed
      // and the owned cacheDir is retained, even though Vite's allSettled
      // teardown usually stops the port (review round 37).
      if (setupFailed) return false;
      return !server?.httpServer?.listening;
    },
    remove: () => directory.remove(),
  }); } catch (primary) {
    try { directory.remove(); } catch (cleanup) {
      throw new AggregateError([primary, cleanup], 'Vite fixture registration and directory retirement failed', { cause: cleanup });
    }
    throw primary;
  }
  // Observes the fixture's own HTTP listener without changing caller config
  // semantics. Vite awaits configureServer hooks sequentially, so a hook that
  // binds a port and then rejects must already find this observer attached.
  // Plugin-level enforce:'pre' alone is not enough for that: Vite 8.4.2 sorts
  // configureServer hooks by hook-level order AFTER plugin-level enforce
  // (getSortedPluginsByHook), so a caller hook in the supported
  // { order: 'pre', handler } ObjectHook form used to run ahead of a plain
  // observer function, could bind a port and reject before the 'listening'
  // handler attached, and Vite's unwind hides the shutdown outcome behind the
  // setup error — a false released receipt (review round 42). The observer
  // therefore registers its own configureServer with the same order:'pre'
  // rank: equal ranks keep registration order and this observer is prepended
  // ahead of every caller plugin, and no internal Vite plugin uses an
  // order:'pre' configureServer hook, so nothing can attach ahead of it.
  // Middleware-mode fixtures have no httpServer and never listen, and the
  // wrapper never listens on its own, so this can only fire for a port a
  // caller-owned hook actually bound (review round 37).
  const listeningObserver = {
    name: 'pinvou-vite-fixture-listen-observer',
    enforce: 'pre',
    configureServer: {
      order: 'pre',
      handler(observedServer) {
        observedServer.httpServer?.once('listening', () => { reachedListening = true; });
      },
    },
  };
  const callerPlugins = Array.isArray(config.plugins) ? config.plugins : config.plugins ? [config.plugins] : [];
  try {
    const vitePromise = Promise.resolve().then(() => createViteServer({
      ...config,
      plugins: [listeningObserver, ...callerPlugins],
      cacheDir: directory.path,
      server: { ...config.server, host: '127.0.0.1', port: 0, strictPort: true, hmr: false, ws: config.server?.middlewareMode ? false : {}, watch: null },
    }));
    // If setup times out while Vite is still starting, the late server (if one
    // ever materialises) must still be closed, and only its actual confirmed
    // shutdown may confirm the release. Route the late close through the same
    // memoised closeNative the scope close uses: a close that already ran as
    // a no-op is re-armed here once a real server exists, while a scope close
    // that is still pending joins the same close instead of closing twice.
    // Handlers are attached up front so neither late fulfilment nor late
    // rejection can surface as an unhandled rejection.
    vitePromise.then((lateServer) => {
      if (!setupTimedOut) return;
      nativeClose = lateServer.close.bind(lateServer);
      nativeClosing = undefined;
      return closeNative().then(() => {
        lateClosedConfirmed = true;
      }, error => console.error('Vite fixture timed-out server close failed', error));
    }, (error) => {
      // A rejection that beats the caller deadline is definitive — the race
      // result is final and the server object will never surface — but it is
      // a known never-started failure only when nothing listened (review
      // round 37). A rejection AFTER the deadline is not definitive at all
      // (see setupTimedOut): the start could already have been listening, and
      // Vite's unwind hides any shutdown failure behind the setup error, so
      // it must stay distinct from setupFailed and leave the receipt to the
      // affirmative-evidence rule in verify (review round 33; round 37 moved
      // the pre-deadline distinction into verify via reachedListening).
      if (setupTimedOut) {
        console.error('Vite fixture timed-out setup rejected without affirmative shutdown evidence', error);
        return;
      }
      setupFailed = true;
    });
    let timer;
    try {
      server = await Promise.race([
        vitePromise,
        new Promise((_, reject) => {
          timer = setTimeout(() => {
            setupTimedOut = true;
            reject(new Error(`Vite fixture setup timeout exceeded after ${setupTimeout}ms`));
          }, setupTimeout);
        }),
      ]);
    } finally { clearTimeout(timer); }
    nativeClose = server.close.bind(server);
    server.close = () => pendingFixtureShutdown() || release();
    settle();
    // A teardown that overlapped setup may already have abandoned this
    // resource on its close deadline. The server did start, so it must still
    // be closed rather than left holding a bound port.
    if (closeRequested) {
      try { await closeNative(); }
      catch (cleanup) { console.error('Vite fixture late shutdown failed', cleanup); }
    }
    return server;
  } catch (primary) {
    settle();
    if (!setupTimedOut) {
      // A definitive rejection files its outcome right here (review round 6).
      // verify decides between the two shapes: a never-started failure
      // verifies immediately and retires the owned directory, while a
      // rejection that had already reached listening cannot confirm (Vite's
      // unwind hides the shutdown outcome, so no affirmative close evidence
      // is available) and files an unconfirmed receipt with the cacheDir
      // retained — the console.error below keeps that evidence gap visible
      // without masking the primary setup error (review round 37). A timeout
      // is different: the setup is still pending, so the resource stays
      // registered with its cacheDir intact and the late-settlement handlers
      // above close any late server; the next scope close then files either
      // a confirmed release (shutdown confirmed) or an unconfirmed receipt
      // (late close failed, a post-deadline rejection whose shutdown was
      // never observable, or the setup never settled at all).
      setupFailed = true;
      try { await release(); } catch (cleanup) { console.error('Vite fixture cleanup failed', cleanup); }
    }
    throw primary;
  }
}
