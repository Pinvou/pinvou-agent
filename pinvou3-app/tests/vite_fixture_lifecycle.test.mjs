import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { createServer, DEFAULT_VITE_SETUP_TIMEOUT_MS, prepareFixtureModules } from './helpers/vite-fixture.mjs';
import { OWNED_DIRECTORY_REMOVAL } from './helpers/fixture-scope.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
const config = { root, configFile: false, logLevel: 'error', optimizeDeps: { noDiscovery: true } };

// Teardown legs are independent: every leg runs even when another rejects, and
// a teardown failure is reported only when the primary run was green, so it can
// never mask the original failure.
async function runTeardownLegs(legs) {
  const errors = [];
  for (const leg of legs) {
    try { await leg(); } catch (error) { errors.push(error); }
  }
  return errors;
}

function surfaceTeardown(primary, teardownErrors) {
  if (primary) {
    for (const error of teardownErrors) console.error('vite fixture teardown failed after a primary failure', error);
    throw primary;
  }
  if (teardownErrors.length) throw new AggregateError(teardownErrors, 'vite fixture teardown failed');
}

test('module readiness includes a delayed static dependency before a browser case starts', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-module-crawl-'));
  fs.writeFileSync(path.join(directory, 'entry.js'), "import {value} from './dependency.js'; export {value};");
  fs.writeFileSync(path.join(directory, 'dependency.js'), 'export const value = 1;');
  let dependencyTransformed = false;
  const server = await createServer({ ...config, root: directory, plugins: [{
    name: 'controlled-delayed-dependency',
    async transform(_code, id) {
      if (id.endsWith('/dependency.js')) {
        await new Promise(resolve => { setTimeout(resolve, 80); });
        dependencyTransformed = true;
      }
    },
  }], server: { middlewareMode: true } });
  let primary;
  try {
    await prepareFixtureModules(server, ['/entry.js']);
    assert.equal(dependencyTransformed, true, 'listener/entry readiness alone is insufficient');
    assert.ok((await server.environments.client.moduleGraph.getModuleByUrl('/dependency.js')).transformResult);
    await assert.rejects(prepareFixtureModules(server, ['/absent.js']), /Failed to load url|does not exist/u);
  } catch (error) { primary = error; }
  const teardownErrors = await runTeardownLegs([
    () => server.close(),
    async () => fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL),
  ]);
  surfaceTeardown(primary, teardownErrors);
});

test('module readiness waits for later entries after Vite first crawl has settled', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-later-crawl-'));
  fs.writeFileSync(path.join(directory, 'early.js'), 'export const early = true;');
  fs.writeFileSync(path.join(directory, 'late.js'), "import './dependency.js'; export const late = true;");
  fs.writeFileSync(path.join(directory, 'dependency.js'), 'export const dependency = true;');
  let dependencyTransformed = false;
  const server = await createServer({ ...config, root: directory, plugins: [{
    name: 'controlled-later-static-dependency',
    async transform(_code, id) {
      if (id.endsWith('/dependency.js')) {
        await new Promise(resolve => { setTimeout(resolve, 100); });
        dependencyTransformed = true;
      }
    },
  }], server: { middlewareMode: true } });
  let primary;
  try {
    await prepareFixtureModules(server, ['/early.js']);
    // Vite resolves this once. It is no longer a barrier for the new graph.
    await server.environments.client.waitForRequestsIdle();
    await prepareFixtureModules(server, ['/late.js']);
    assert.equal(dependencyTransformed, true, 'a settled initial crawl must not report later imports ready');
  } catch (error) { primary = error; }
  const teardownErrors = await runTeardownLegs([
    () => server.close(),
    async () => fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL),
  ]);
  surfaceTeardown(primary, teardownErrors);
});

test('later static preparation handles re-exports and cycles without loading lazy branches', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-static-graph-'));
  fs.writeFileSync(path.join(directory, 'early.js'), 'export const early = true;');
  fs.writeFileSync(path.join(directory, 'entry.js'), "import './cycle.js'; export { value } from './shared.js'; export const lazy = () => import('./lazy.js');");
  fs.writeFileSync(path.join(directory, 'cycle.js'), "import './entry.js'; import './shared.js';");
  fs.writeFileSync(path.join(directory, 'shared.js'), 'export const value = 1;');
  fs.writeFileSync(path.join(directory, 'lazy.js'), 'export const lazy = true;');
  const transformed = new Set();
  const server = await createServer({ ...config, root: directory, plugins: [{
    name: 'controlled-static-graph',
    async transform(_code, id) {
      if (id.endsWith('/shared.js')) await new Promise(resolve => { setTimeout(resolve, 80); });
      transformed.add(path.basename(id));
    },
  }], server: { middlewareMode: true } });
  let primary;
  try {
    await prepareFixtureModules(server, ['/early.js']);
    await prepareFixtureModules(server, ['/entry.js']);
    assert.ok(['entry.js', 'cycle.js', 'shared.js'].every(name => transformed.has(name)));
    assert.equal(transformed.has('lazy.js'), false, 'setup must not execute or eagerly prepare a case-triggered lazy import');
  } catch (error) { primary = error; }
  const teardownErrors = await runTeardownLegs([
    () => server.close(),
    async () => fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL),
  ]);
  surfaceTeardown(primary, teardownErrors);
});

test('a later deep static transform failure remains a setup failure', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-static-error-'));
  fs.writeFileSync(path.join(directory, 'early.js'), 'export const early = true;');
  fs.writeFileSync(path.join(directory, 'entry.js'), "import './dependency.js';");
  fs.writeFileSync(path.join(directory, 'dependency.js'), 'export const value = 1;');
  const server = await createServer({ ...config, root: directory, logLevel: 'silent', plugins: [{
    name: 'controlled-late-static-failure',
    async transform(_code, id) {
      if (id.endsWith('/dependency.js')) {
        await new Promise(resolve => { setTimeout(resolve, 80); });
        throw new Error('controlled late static transform failure');
      }
    },
  }], server: { middlewareMode: true } });
  let primary;
  try {
    await prepareFixtureModules(server, ['/early.js']);
    await assert.rejects(prepareFixtureModules(server, ['/entry.js']), /controlled late static transform failure/u);
  } catch (error) { primary = error; }
  const teardownErrors = await runTeardownLegs([
    () => server.close(),
    async () => fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL),
  ]);
  surfaceTeardown(primary, teardownErrors);
});

test('module setup propagates failure, enforces one bounded deadline and never retries', async () => {
  const failure = new Error('controlled fixture transform failure');
  let calls = 0;
  const server = { environments: { client: {
    transformRequest() { calls++; throw failure; },
    waitForRequestsIdle() { throw new Error('must not report readiness after a failed transform'); },
  } } };
  await assert.rejects(prepareFixtureModules(server, ['/entry.js']), error => error === failure);
  assert.equal(calls, 1);
  server.environments.client.transformRequest = async () => ({ code: 'entry' });
  server.environments.client.waitForRequestsIdle = () => new Promise(() => {});
  await assert.rejects(prepareFixtureModules(server, ['/entry.js'], { timeoutMs: 20 }), /setup budget exceeded/u);
  for (const entry of ['https://example.org/x.js', '//example.org/x.js', '/../x.js', '/x.js?fetch']) {
    await assert.rejects(prepareFixtureModules(server, [entry]), /root-relative paths/u);
  }
});

test('two middleware fixtures have private optimizer output and no default WebSocket listener', async () => {
  const servers = [];
  let primary;
  try {
    servers.push(await createServer({ ...config, server: { middlewareMode: true } }));
    servers.push(await createServer({ ...config, server: { middlewareMode: true } }));
    assert.notEqual(servers[0].config.cacheDir, servers[1].config.cacheDir);
    for (const server of servers) {
      assert.equal(server.config.server.hmr, false);
      assert.equal(server.config.server.ws, false);
      assert.ok(fs.existsSync(server.config.cacheDir));
    }
    await servers[0].close();
    await servers[0].close();
    assert.equal(fs.existsSync(servers[0].config.cacheDir), false);
    assert.equal(fs.existsSync(servers[1].config.cacheDir), true);
  } catch (error) { primary = error; }
  const results = await Promise.allSettled(servers.map(server => server.close()));
  surfaceTeardown(primary, results.filter(result => result.status === 'rejected').map(result => result.reason));
});

test('two HTTP fixtures bind distinct dynamic ports and closing one leaves the other alive', async () => {
  const servers = [];
  let primary;
  try {
    for (let index = 0; index < 2; index++) {
      const server = await createServer(config);
      servers.push(server);
      await server.listen();
    }
    const ports = servers.map(server => server.httpServer.address().port);
    assert.notEqual(ports[0], ports[1]);
    // Vite injects its browser client even with hmr:false. It must be able to
    // connect on each fixture's HTTP port, without a separate fixed listener.
    for (const port of ports) {
      const socket = new WebSocket(`ws://127.0.0.1:${port}/`, 'vite-hmr');
      try {
        await new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error('owned Vite WebSocket did not connect')), 5000);
          socket.addEventListener('open', () => { clearTimeout(timer); resolve(); }, { once: true });
          socket.addEventListener('error', () => { clearTimeout(timer); reject(new Error('owned Vite WebSocket failed')); }, { once: true });
        });
      } finally { socket.close(); }
    }
    await servers[0].close();
    assert.equal(servers[0].httpServer.listening, false);
    assert.equal(servers[1].httpServer.listening, true);
    const response = await fetch(`http://127.0.0.1:${ports[1]}/__fixture_lifecycle_ping__`);
    assert.equal(response.status, 404);
  } catch (error) { primary = error; }
  const results = await Promise.allSettled(servers.map(server => server.close()));
  surfaceTeardown(primary, results.filter(result => result.status === 'rejected').map(result => result.reason));
});

// 开源侧无 scripts/ci-fixture-process.py（官方侧 CI 进程树所有权 harness，
// 不随开源侧分发），其 receipt/cleanup_failed 探针用例随宿主剥离；
// 其余用例（含 fixture-scope 自身的 signal/peer 清理四态）不依赖该脚本。

for (const mode of ['http', 'middleware', 'mixed', 'beforeExit']) {
  test(`native Vite and signal-exit wait for shared peer cleanup: ${mode}`, () => {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-signal-probe-'));
    try {
      const ledger = path.join(directory, 'resources');
      fs.mkdirSync(ledger);
      const scope = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
      const vite = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
      const source = `
        import {fixtureScope} from ${JSON.stringify(scope)};
        import {createServer} from ${JSON.stringify(vite)};
        fixtureScope.register({kind:'probe',id:'peer',
          async close(){
            ${mode === 'beforeExit' ? "process.emit('SIGTERM');" : ''}
            await new Promise(resolve=>setImmediate(resolve));console.log('PEER_CLOSED');},
          remove(){console.log('PEER_REMOVED');}});
        const servers=[];
        for(let i=0;i<2;i++){
          const server=await createServer({...${JSON.stringify(config)},
            server:{middlewareMode:${JSON.stringify(['middleware', 'beforeExit'].includes(mode))}}});
          ${['middleware', 'beforeExit'].includes(mode) ? '' : 'await server.listen();'}servers.push(server);
        }
        ${mode === 'beforeExit' ? "process.emit('beforeExit',0);" : mode === 'mixed'
          ? "process.emit('SIGINT');process.emit('SIGTERM');"
          : "if(process.platform==='win32')process.emit('SIGTERM');else process.kill(process.pid,'SIGTERM');"}
      `;
      // 外层预算须严格大于 fixture-scope 的 30s 强退看门狗，慢机上方 SIGKILL 才不会抢先于内层强退。
      const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
        env: { ...process.env, PINVOU_CI_RESOURCE_LEDGER: ledger }, encoding: 'utf8', timeout: 60_000, windowsHide: true,
      });
      assert.equal(result.status, mode === 'mixed' ? 130 : 143, result.stderr);
      assert.match(result.stdout, /PEER_CLOSED/);
      assert.match(result.stdout, /PEER_REMOVED/);
      const receipts = fs.readdirSync(ledger).map(file => JSON.parse(fs.readFileSync(path.join(ledger, file))));
      assert.equal(receipts.length, 3);
      assert.ok(receipts.every(receipt => receipt.state === 'released'));
    } finally { fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL); }
  });
}

// Child ESM import specifiers must stay file URLs (new URL(...).href, as in
// the signal-probe loop above): fileURLToPath yields drive-letter paths on
// Windows ("C:\..."), and Node's ESM loader rejects those with
// ERR_UNSUPPORTED_ESM_URL_SCHEME before the module even loads. Filesystem
// paths remain correct for file operations (fs.existsSync(gate) below).
const helperImport = name => new URL(`./helpers/${name}`, import.meta.url).href;
const assertFileUrlSpecifier = specifier => {
  assert.equal(new URL(specifier).protocol, 'file:', `child import specifier must be a file URL, got ${specifier}`);
  return specifier;
};

const setupFailureSource = ({ viteModule, scopeModule }) => `
    import { createServer } from ${JSON.stringify(viteModule)};
    import { fixtureScope } from ${JSON.stringify(scopeModule)};
    try {
      await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'error',
        plugins: [{ name: 'controlled-setup-boom', configureServer() { throw new Error('boom'); } }] });
      console.log('UNEXPECTED_SETUP_SUCCESS');
    } catch (error) {
      console.log('SETUP_FAILED:', error.message);
    }
    await fixtureScope.close();
    console.log('SCOPE_CLOSED');
  `;

const inFlightTeardownSource = ({ gate, viteModule, scopeModule }) => `
    import fs from 'node:fs';
    import path from 'node:path';
    import { createServer } from ${JSON.stringify(viteModule)};
    import { fixtureScope } from ${JSON.stringify(scopeModule)};
    const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;
    const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;
    const gate = ${JSON.stringify(gate)};
    const pending = createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'error',
      optimizeDeps: { noDiscovery: true },
      plugins: [{ name: 'controlled-in-flight-setup', async configureServer(server) {
        // Bind a real port while setup is still unsettled, then hold it.
        await server.listen();
        while (!fs.existsSync(gate)) await new Promise(resolve => setTimeout(resolve, 10));
      } }] });
    pending.catch(() => {});
    const closing = fixtureScope.close();
    closing.catch(() => {});
    await new Promise(resolve => setTimeout(resolve, 300));
    const interim = fs.readdirSync(ledger).map(file => JSON.parse(fs.readFileSync(path.join(ledger, file), 'utf8')).state);
    console.log('INTERIM_RECEIPTS:' + JSON.stringify(interim));
    console.log('INTERIM_FIXTURE_DIRS:' + JSON.stringify(fs.readdirSync(fixtureRoot)));
    fs.writeFileSync(gate, 'release');
    const server = await pending;
    await closing;
    console.log('LISTENING_AFTER_CLOSE:' + server.httpServer.listening);
    console.log('FINAL_RECEIPTS:' + JSON.stringify(fs.readdirSync(ledger)
      .map(file => JSON.parse(fs.readFileSync(path.join(ledger, file), 'utf8')).state)));
    console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fs.readdirSync(fixtureRoot)));
    // Every marker is already published and the scope is closed. Exit now so a
    // leaked listener cannot turn this assertion into a spawnSync timeout.
    process.exit(0);
  `;

test('a failed setup must retire the owned directory and confirm the receipt', async () => {
  // Counter-example (round-6 review): when createViteServer threw, the old verify
  // stayed poisoned by setupFailed, closeOnly never confirmed, destroy skipped,
  // and a never-started server leaked its pinvou-vite-* cache directory plus a
  // misleading unconfirmed receipt. A never-started server needs no shutdown
  // confirmation: close verification passes and remove() retires the directory.
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-setup-fail-'));
  const ledger = path.join(directory, 'ledger');
  const fixtureRoot = path.join(directory, 'fixtures');
  fs.mkdirSync(ledger);
  fs.mkdirSync(fixtureRoot);
  const source = setupFailureSource({
    viteModule: assertFileUrlSpecifier(helperImport('vite-fixture.mjs')),
    scopeModule: assertFileUrlSpecifier(helperImport('fixture-scope.mjs')),
  });
  try {
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env: { ...process.env, PINVOU_CI_RESOURCE_LEDGER: ledger, PINVOU_CI_FIXTURE_ROOT: fixtureRoot },
      encoding: 'utf8', timeout: 60_000, windowsHide: true,
    });
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /SETUP_FAILED: boom/);
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/);
    assert.match(result.stdout, /SCOPE_CLOSED/);
    const receipts = fs.readdirSync(ledger).map(file => JSON.parse(fs.readFileSync(path.join(ledger, file))));
    assert.equal(receipts.length, 1);
    assert.equal(receipts[0].kind, 'vite');
    assert.equal(receipts[0].state, 'released',
      'a never-started fixture must file a confirmed release, not an unconfirmed retention');
    assert.doesNotMatch(result.stderr, /was not confirmed/u);
    // The receipt alone is not proof: assert the owned directory is really gone.
    assert.deepEqual(fs.readdirSync(fixtureRoot), [],
      'a never-started fixture must retire its owned directory, not leak a pinvou-vite-* cache dir');
  } finally { fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL); }
});

test('generated child sources import helper modules through file URLs, never drive-letter paths', () => {
  // Windows regression guard: the two child sources below used
  // fileURLToPath() specifiers, and on Windows Node's ESM loader rejected
  // the resulting "C:\..." specifier with ERR_UNSUPPORTED_ESM_URL_SCHEME
  // before the child loaded anything. assertFileUrlSpecifier must reject that
  // shape on every platform for this pin to hold on macOS, where a bare
  // absolute path happens to load fine.
  const sources = [
    setupFailureSource({
      viteModule: helperImport('vite-fixture.mjs'),
      scopeModule: helperImport('fixture-scope.mjs'),
    }),
    inFlightTeardownSource({
      gate: path.join(os.tmpdir(), 'pinvou-vite-specifier-gate'),
      viteModule: helperImport('vite-fixture.mjs'),
      scopeModule: helperImport('fixture-scope.mjs'),
    }),
  ];
  for (const source of sources) {
    for (const name of ['vite-fixture.mjs', 'fixture-scope.mjs']) {
      const specifier = helperImport(name);
      assert.ok(source.includes(`from ${JSON.stringify(specifier)}`), `child source must import ${name} via its URL specifier`);
      assertFileUrlSpecifier(specifier);
    }
  }
  // The exact pre-fix shape: a drive-letter filesystem path parses with a
  // non-file scheme (or throws), never file:.
  const driveLetter = process.platform === 'win32'
    ? fileURLToPath(helperImport('vite-fixture.mjs'))
    : `C:${fileURLToPath(helperImport('vite-fixture.mjs'))}`;
  let rejected;
  try { rejected = new URL(driveLetter).protocol !== 'file:'; } catch { rejected = true; }
  assert.ok(rejected, 'a drive-letter path must not pass the file-URL specifier check');
});

test('teardown overlapping an unsettled setup confirms nothing and still closes the started server', () => {
  // Counter-example: teardown begins while createViteServer is unsettled. The
  // previous verify passed immediately, so it deleted the cacheDir a starting
  // server still needed, filed a released receipt and memoised release(); a
  // later server.close() then never closed the native server and the bound port
  // survived.
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-inflight-'));
  const ledger = path.join(directory, 'ledger');
  const fixtureRoot = path.join(directory, 'fixtures');
  const gate = path.join(directory, 'release-gate');
  fs.mkdirSync(ledger);
  fs.mkdirSync(fixtureRoot);
  const source = inFlightTeardownSource({
    gate,
    viteModule: assertFileUrlSpecifier(helperImport('vite-fixture.mjs')),
    scopeModule: assertFileUrlSpecifier(helperImport('fixture-scope.mjs')),
  });
  try {
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env: { ...process.env, PINVOU_CI_RESOURCE_LEDGER: ledger, PINVOU_CI_FIXTURE_ROOT: fixtureRoot },
      encoding: 'utf8', timeout: 60_000, windowsHide: true,
    });
    assert.match(result.stdout, /INTERIM_RECEIPTS:\["registered"\]/,
      'an unsettled setup must never be confirmed or filed as released');
    assert.match(result.stdout, /INTERIM_FIXTURE_DIRS:\["pinvou-vite-/,
      'an unsettled setup must keep the owned cacheDir a starting server still needs');
    assert.match(result.stdout, /LISTENING_AFTER_CLOSE:false/,
      'a server that did start must always be closed, leaving no bound port');
    assert.match(result.stdout, /FINAL_RECEIPTS:\["released"\]/);
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\[\]/);
    assert.equal(result.status, 0, result.stderr);
  } finally { fs.rmSync(directory, OWNED_DIRECTORY_REMOVAL); }
});

function privateTimeoutProbeEnv(tmpParent, extra = {}) {
  const ledger = path.join(tmpParent, 'ledger');
  const fixtureRoot = path.join(tmpParent, 'fixtures');
  fs.mkdirSync(ledger);
  fs.mkdirSync(fixtureRoot);
  return {
    env: {
      ...process.env,
      TMPDIR: tmpParent,
      TMP: tmpParent,
      TEMP: tmpParent,
      PINVOU_CI_RESOURCE_LEDGER: ledger,
      PINVOU_CI_FIXTURE_ROOT: fixtureRoot,
      ...extra,
    },
    ledger,
    fixtureRoot,
  };
}

const OBSERVE_FIXTURE_ROOT = "const seen = fs.readdirSync(process.env.PINVOU_CI_FIXTURE_ROOT).filter(name => name.startsWith('pinvou-vite-')); console.log('OBSERVED_VITE_FIXTURES:' + JSON.stringify(seen));";

// Round-37 review P3: the caller deadline can fire while the hook is still
// inside `await server.listen()` on a slow agent, so a probe loop that reads
// the captured port would crash on `undefined` instead of observing the
// shutdown. Every child waits a bounded time for the hook's listener-ready
// marker (the port assignment) before it starts probing the port.
const WAIT_LISTENER_READY = [
  'const listenerReadyDeadline = Date.now() + 8000;',
  'while (latePort === undefined && Date.now() < listenerReadyDeadline) {',
  '  await new Promise(resolve => setTimeout(resolve, 20));',
  '}',
  'if (latePort === undefined) throw new Error("plugin listener never became ready within its bound");',
].join('\n');

// `expectedState` distinguishes the two legitimate endings of a caller-side
// setup timeout: 'released' (the late server actually settled and its
// confirmed shutdown let the scope release) versus a non-released retention
// ('registered' for a child that died before any close could run, or
// 'unconfirmed' for a close that ran without a confirmed shutdown). In both
// non-released endings the owned cacheDir must survive: a timeout is not a
// definitive setup rejection, so the receipt must never masquerade as
// released and the cache must stay until an actual shutdown is confirmed.
function assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, expectedState) {
  const match = /OBSERVED_VITE_FIXTURES:(\[[^\n]*\])/u.exec(result.stdout);
  assert.ok(match, `probe must observe its fixture dir under PINVOU_CI_FIXTURE_ROOT; stdout=${result.stdout} stderr=${result.stderr}`);
  assert.ok(JSON.parse(match[1]).length > 0,
    `probe must create a pinvou-vite-* dir inside private PINVOU_CI_FIXTURE_ROOT before timing out, saw ${match[1]}`);
  const receipts = fs.readdirSync(ledger).filter(name => name.endsWith('.json'))
    .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')));
  assert.ok(receipts.length > 0, 'timeout probe must file receipts into its private ledger');
  if (expectedState === 'released') {
    assert.deepEqual(fs.readdirSync(fixtureRoot), [],
      'a timed-out probe whose late server closed cleanly must leave its private PINVOU_CI_FIXTURE_ROOT empty');
    assert.deepEqual(fs.readdirSync(tmpParent).filter(name => name.startsWith('pinvou-vite-')), [],
      'a released timeout probe must leave no pinvou-vite-* directories in its private TMPDIR');
    assert.ok(receipts.every(receipt => receipt.schema === 1 && receipt.state === 'released'),
      `timeout probe receipts in private ledger must all be released: ${JSON.stringify(receipts)}`);
  } else {
    // The cacheDir lives under the private PINVOU_CI_FIXTURE_ROOT (TMPDIR
    // only hosts that root and the ledger), so retention is observable there.
    assert.deepEqual(fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-')).length, 1,
      `an unconfirmed timeout probe must retain exactly its pinvou-vite-* cacheDir, saw ${JSON.stringify(fs.readdirSync(fixtureRoot))}`);
    assert.ok(receipts.every(receipt => receipt.schema === 1 && receipt.state === expectedState),
      `timeout probe receipts must all stay ${expectedState}, never released: ${JSON.stringify(receipts)}`);
  }
}

test('Vite setup timeout option and env override are validated and bounded', async t => {
  assert.equal(DEFAULT_VITE_SETUP_TIMEOUT_MS, 30_000);
  for (const setupTimeoutMs of [0, -1, 1.5, 600_001, '500']) {
    await assert.rejects(createServer({ ...config, setupTimeoutMs }), /setupTimeoutMs must be an integer between 1 and 600000/u);
  }
  const envDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-env-timeout-'));
  t.after(() => fs.rmSync(envDir, OWNED_DIRECTORY_REMOVAL));
  const fixtureModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
  const source = [
    "import fs from 'node:fs';",
    `const { createServer } = await import(${JSON.stringify(fixtureModule)});`,
    `await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent', optimizeDeps: { noDiscovery: true },`,
    `  plugins: [{ name: 'env-hung-setup', configureServer() { ${OBSERVE_FIXTURE_ROOT} return new Promise(() => {}); } }] });`,
  ].join('\n');
  const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(envDir, { PINVOU_VITE_SETUP_TIMEOUT_MS: '400' });
  const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
    env, encoding: 'utf8', timeout: 20_000,
  });
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stderr, /Vite fixture setup timeout exceeded after 400ms/u);
  // A hung setup never confirms a shutdown, so the receipt stays unfiled as
  // released and the cacheDir is retained. The top-level rejection kills this
  // child before any close runs, hence 'registered' (round-31 review P2).
  assertTimeoutProbeCleanup({ tmpParent: envDir, ledger, fixtureRoot }, result, 'registered');
});

test('hung Vite setup in a plain Node child rejects with a timeout marker, exits non-zero and removes its cache dir', () => {
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-hung-plain-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const source = [
      "import fs from 'node:fs';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      "  optimizeDeps: { noDiscovery: true }, setupTimeoutMs: 500,",
      `  plugins: [{ name: 'never-settling-configure-server', configureServer() { ${OBSERVE_FIXTURE_ROOT} return new Promise(() => {}); } }] });`,
      "console.log('UNEXPECTED_SETUP_SUCCESS');",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const started = Date.now();
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 20_000,
    });
    assert.equal(result.error, undefined, result.stderr);
    assert.ok(Date.now() - started < 10_000, 'hung setup must fail via its setup timeout, not a 30s+ exit deadline');
    assert.notEqual(result.status, 0, `hung Vite setup must never exit 0; stdout=${result.stdout}`);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /Vite fixture setup timeout exceeded after 500ms/u);
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    // Same unconfirmed-retention contract as the env probe above: the hung
    // setup is never a definitive rejection, so released is never filed.
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'registered');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('hung Vite setup before test registration under node --test fails the file with zero passing tests', () => {
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-hung-runner-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const testFile = path.join(tmpParent, 'hung-vite.test.mjs');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    fs.writeFileSync(testFile, [
      "import test from 'node:test';",
      "import assert from 'node:assert/strict';",
      "import fs from 'node:fs';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      "  optimizeDeps: { noDiscovery: true }, setupTimeoutMs: 500,",
      `  plugins: [{ name: 'never-settling-configure-server', configureServer() { ${OBSERVE_FIXTURE_ROOT} return new Promise(() => {}); } }] });`,
      "test('never reached', () => { assert.ok(true); });",
      '',
    ].join('\n'));
    delete env.NODE_TEST_CONTEXT;
    const result = spawnSync(process.execPath, ['--test', testFile], {
      env, encoding: 'utf8', timeout: 20_000,
    });
    assert.equal(result.error, undefined, result.stderr);
    assert.notEqual(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout + result.stderr, /Vite fixture setup timeout exceeded after 500ms/u);
    assert.match(result.stdout, /pass 0\b/u, result.stdout);
    assert.doesNotMatch(result.stdout, /pass 1\b/u, result.stdout);
    // The runner child never confirms a shutdown for the hung setup, so its
    // receipt must stay non-released and its cacheDir retained.
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'registered');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('a createViteServer that settles after the timeout is closed and releases only after the confirmed shutdown', () => {
  // Round-31 review P2: the old timeout path treated the caller deadline as a
  // definitive setup rejection, released the receipt and removed the cacheDir
  // while createViteServer was still pending — and this hook is already
  // listening on a real port during that interval. The interim state must
  // keep the resource registered with its cache intact, and only the late
  // server's confirmed shutdown may file released.
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-late-settle-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
    // The child drives its own scope close after observing the late server's
    // listener actually stop accepting connections: the shared memoised
    // native close guarantees that close() joins the late shutdown (and its
    // confirmation) rather than racing it, in every interleaving.
    const source = [
      "import fs from 'node:fs';",
      "import net from 'node:net';",
      "import path from 'node:path';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
      'const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;',
      'const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;',
      "const receiptStates = () => fs.readdirSync(ledger).filter(name => name.endsWith('.json'))",
      "  .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')).state);",
      "const fixtureDirs = () => fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-'));",
      'let latePort;',
      'try {',
      `  await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      "    optimizeDeps: { noDiscovery: true }, setupTimeoutMs: 200,",
      "    plugins: [{ name: 'slow-listening-configure-server', async configureServer(server) {",
      `      ${OBSERVE_FIXTURE_ROOT}`,
      '      await server.listen();',
      '      latePort = server.httpServer.address().port;',
      '      await new Promise(resolve => setTimeout(resolve, 900));',
      "    } }] });",
      "  console.log('UNEXPECTED_SETUP_SUCCESS');",
      '} catch (error) {',
      "  console.log('CAUGHT_TIMEOUT:' + error.message);",
      '}',
      "console.log('INTERIM_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('INTERIM_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
      `${WAIT_LISTENER_READY}`,
      'const lateShutdownDeadline = Date.now() + 8000;',
      'while (Date.now() < lateShutdownDeadline) {',
      '  const stillOpen = await new Promise(resolve => {',
      '    const socket = net.connect({ port: latePort, host: "127.0.0.1" });',
      '    socket.once("connect", () => { socket.destroy(); resolve(true); });',
      '    socket.once("error", () => resolve(false));',
      '  });',
      '  if (!stillOpen) break;',
      '  await new Promise(resolve => setTimeout(resolve, 20));',
      '}',
      'if (Date.now() >= lateShutdownDeadline) throw new Error("late server listener never closed");',
      'await fixtureScope.close();',
      "console.log('FINAL_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 15_000,
    });
    assert.equal(result.error, undefined, `child must exit on its own without leaked late-server handles: ${result.stderr}`);
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /CAUGHT_TIMEOUT:Vite fixture setup timeout exceeded after 200ms/u);
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    assert.match(result.stdout, /INTERIM_RECEIPTS:\["registered"\]/u,
      'during the timeout interval the receipt must never be filed as released');
    assert.match(result.stdout, /INTERIM_FIXTURE_DIRS:\["pinvou-vite-/u,
      'during the timeout interval the owned cacheDir must survive for the still-settling server');
    assert.match(result.stdout, /FINAL_RECEIPTS:\["released"\]/u,
      'only the late server\u2019s confirmed shutdown may file released');
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\[\]/u);
    assert.doesNotMatch(result.stderr, /timed-out server close failed/u);
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'released');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('a failed late close files an unconfirmed receipt and retains the owned cacheDir', () => {
  // Round-31 review P2: even when the late-materialised server is closed
  // through the timeout path, a close that fails must not leave a released
  // receipt behind: verification stays unconfirmed and the cacheDir is
  // retained. The httpServer itself is still torn down by Vite's allSettled
  // teardown before the controlled closeServer hook throws, so the failure
  // is observable exactly as an unconfirmed shutdown, not a live listener.
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-late-close-fail-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
    // Same deterministic child structure as the late-settle test above: the
    // child waits for the listener to stop accepting, then drives the scope
    // close so the FINAL markers observe the settled lifecycle state.
    const source = [
      "import fs from 'node:fs';",
      "import net from 'node:net';",
      "import path from 'node:path';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
      'const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;',
      'const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;',
      "const receiptStates = () => fs.readdirSync(ledger).filter(name => name.endsWith('.json'))",
      "  .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')).state);",
      "const fixtureDirs = () => fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-'));",
      'let latePort;',
      'try {',
      `  await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      "    optimizeDeps: { noDiscovery: true }, setupTimeoutMs: 200,",
      "    plugins: [{ name: 'controlled-late-close-failure', async configureServer(server) {",
      `      ${OBSERVE_FIXTURE_ROOT}`,
      '      await server.listen();',
      '      latePort = server.httpServer.address().port;',
      "      console.log('LATE_LISTEN_PORT:' + latePort);",
      '      await new Promise(resolve => setTimeout(resolve, 900));',
      '    }, closeServer() { throw new Error(\'controlled late close failure\'); } }] });',
      "  console.log('UNEXPECTED_SETUP_SUCCESS');",
      '} catch (error) {',
      "  console.log('CAUGHT_TIMEOUT:' + error.message);",
      '}',
      `${WAIT_LISTENER_READY}`,
      'const lateShutdownDeadline = Date.now() + 8000;',
      'while (Date.now() < lateShutdownDeadline) {',
      '  const stillOpen = await new Promise(resolve => {',
      '    const socket = net.connect({ port: latePort, host: "127.0.0.1" });',
      '    socket.once("connect", () => { socket.destroy(); resolve(true); });',
      '    socket.once("error", () => resolve(false));',
      '  });',
      '  if (!stillOpen) break;',
      '  await new Promise(resolve => setTimeout(resolve, 20));',
      '}',
      'if (Date.now() >= lateShutdownDeadline) throw new Error("late server listener never closed");',
      'try { await fixtureScope.close(); } catch (error) { console.log(\'SCOPE_CLOSE_FAILED:\' + error.message); }',
      "console.log('FINAL_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 15_000,
    });
    assert.equal(result.error, undefined, `child must exit on its own without leaked handles: ${result.stderr}`);
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /LATE_LISTEN_PORT:\d+/u,
      'the hook must have bound a real port while setup was still unsettled');
    assert.match(result.stdout, /CAUGHT_TIMEOUT:Vite fixture setup timeout exceeded after 200ms/u);
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    assert.match(result.stderr, /Vite fixture timed-out server close failed/u);
    assert.match(result.stderr, /controlled late close failure/u);
    assert.match(result.stdout, /SCOPE_CLOSE_FAILED:fixture scope did not become clean/u,
      'the scope close must refuse to confirm a shutdown whose late close failed');
    assert.match(result.stdout, /FINAL_RECEIPTS:\["unconfirmed"\]/u,
      'a failed late close must never leave a released receipt behind');
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\["pinvou-vite-/u,
      'a failed late close must retain the owned cacheDir instead of deleting it under the close attempt');
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'unconfirmed');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('a late setup rejection cannot hide a failed shutdown from the timeout receipt', () => {
  // Round-33 review P2: the rejection handler used to set setupFailed
  // unconditionally and verification checked that flag before the deadline,
  // so a configureServer rejection that materialised after the caller timeout
  // promoted the receipt to released and deleted the cacheDir even though the
  // start could already have been listening and its shutdown was never
  // observed. In the locked Vite 8.4.2 package the unwind of a rejected setup
  // attempts server.close() internally (dist/node/chunks/node.js:26021-26043),
  // swallows a failing closeServer hook, and rethrows only the setup error —
  // with the hook running after HTTP teardown (25841-25856) — so the listener
  // below stops accepting even though the fixture never confirmed a shutdown.
  // Same listener and failing closeServer hook as the failed-late-close test
  // above, plus a delayed configureServer throw; the post-deadline rejection
  // must stay distinct from a known pre-start failure and require affirmative
  // shutdown evidence: an unconfirmed receipt and a retained cacheDir.
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-late-reject-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
    // Same deterministic child structure as the failed-late-close test above:
    // the child waits for the listener to stop accepting, then drives the
    // scope close so the FINAL markers observe the settled lifecycle state.
    const source = [
      "import fs from 'node:fs';",
      "import net from 'node:net';",
      "import path from 'node:path';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
      'const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;',
      'const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;',
      "const receiptStates = () => fs.readdirSync(ledger).filter(name => name.endsWith('.json'))",
      "  .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')).state);",
      "const fixtureDirs = () => fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-'));",
      'let latePort;',
      'try {',
      `  await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      "    optimizeDeps: { noDiscovery: true }, setupTimeoutMs: 200,",
      "    plugins: [{ name: 'controlled-late-rejecting-configure-server', async configureServer(server) {",
      `      ${OBSERVE_FIXTURE_ROOT}`,
      '      await server.listen();',
      '      latePort = server.httpServer.address().port;',
      "      console.log('LATE_LISTEN_PORT:' + latePort);",
      '      await new Promise(resolve => setTimeout(resolve, 900));',
      "      console.log('LATE_SETUP_THROWING');",
      "      throw new Error('controlled combined setup failure');",
      "    }, closeServer() { throw new Error('controlled late close failure'); } }] });",
      "  console.log('UNEXPECTED_SETUP_SUCCESS');",
      '} catch (error) {',
      "  console.log('CAUGHT_TIMEOUT:' + error.message);",
      '}',
      `${WAIT_LISTENER_READY}`,
      'const lateShutdownDeadline = Date.now() + 8000;',
      'while (Date.now() < lateShutdownDeadline) {',
      '  const stillOpen = await new Promise(resolve => {',
      '    const socket = net.connect({ port: latePort, host: "127.0.0.1" });',
      '    socket.once("connect", () => { socket.destroy(); resolve(true); });',
      '    socket.once("error", () => resolve(false));',
      '  });',
      '  if (!stillOpen) break;',
      '  await new Promise(resolve => setTimeout(resolve, 20));',
      '}',
      'if (Date.now() >= lateShutdownDeadline) throw new Error("late server listener never closed");',
      'try { await fixtureScope.close(); } catch (error) { console.log(\'SCOPE_CLOSE_FAILED:\' + error.message); }',
      "console.log('FINAL_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 15_000,
    });
    assert.equal(result.error, undefined, `child must exit on its own without leaked handles: ${result.stderr}`);
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /LATE_LISTEN_PORT:\d+/u,
      'the hook must have bound a real port while setup was still unsettled');
    assert.match(result.stdout, /CAUGHT_TIMEOUT:Vite fixture setup timeout exceeded after 200ms/u);
    assert.match(result.stdout, /LATE_SETUP_THROWING/u,
      'the setup rejection must materialise after the caller deadline, not before it');
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    assert.match(result.stderr, /Vite fixture timed-out setup rejected without affirmative shutdown evidence/u,
      'the post-deadline rejection must be reported on its own channel, distinct from a pre-start failure');
    assert.match(result.stderr, /controlled combined setup failure/u);
    assert.match(result.stdout, /SCOPE_CLOSE_FAILED:fixture scope did not become clean/u,
      'the scope close must refuse to confirm a shutdown the fixture never observed');
    assert.match(result.stdout, /FINAL_RECEIPTS:\["unconfirmed"\]/u,
      'a late setup rejection must never promote the receipt to released');
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\["pinvou-vite-/u,
      'without affirmative shutdown evidence the owned cacheDir must be retained');
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'unconfirmed');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('an early setup rejection stays a confirmed never-started release even with a failing closeServer hook', () => {
  // Round-33 review control, contrast for the post-deadline rejection above:
  // a rejection that beats the caller deadline is a definitive pre-start
  // failure (round-6 contract) and must keep filing a released receipt and
  // retiring the owned directory, even though Vite's unwind runs the failing
  // closeServer hook while rethrowing the setup error — nothing ever listened.
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-early-reject-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
    const source = [
      "import fs from 'node:fs';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
      'const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;',
      'const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;',
      "const receiptStates = () => fs.readdirSync(ledger).filter(name => name.endsWith('.json'))",
      "  .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')).state);",
      "const fixtureDirs = () => fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-'));",
      'try {',
      `  await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      "    plugins: [{ name: 'controlled-early-rejecting-configure-server', configureServer() {",
      `      ${OBSERVE_FIXTURE_ROOT}`,
      "      throw new Error('controlled early setup failure');",
      "    }, closeServer() { throw new Error('controlled early close failure'); } }] });",
      "  console.log('UNEXPECTED_SETUP_SUCCESS');",
      '} catch (error) {',
      "  console.log('SETUP_FAILED:' + error.message);",
      '}',
      'await fixtureScope.close();',
      "console.log('SCOPE_CLOSED');",
      "console.log('FINAL_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 15_000,
    });
    assert.equal(result.error, undefined, `child must exit on its own without leaked handles: ${result.stderr}`);
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /OBSERVED_VITE_FIXTURES:\["pinvou-vite-/u,
      'the owned cacheDir must exist before the rejection is observed');
    assert.match(result.stdout, /SETUP_FAILED:controlled early setup failure/u);
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    assert.match(result.stdout, /SCOPE_CLOSED/u);
    assert.doesNotMatch(result.stdout, /SCOPE_CLOSE_FAILED/u);
    assert.match(result.stdout, /FINAL_RECEIPTS:\["released"\]/u,
      'a rejection that beats the caller deadline stays a confirmed never-started release');
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\[\]/u);
    assert.doesNotMatch(result.stderr, /shutdown was not confirmed/u);
    assert.doesNotMatch(result.stderr, /timed-out setup rejected/u,
      'a rejection before the caller deadline must not use the post-deadline channel');
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'released');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('a pre-deadline setup rejection after listening files an unconfirmed receipt with a failing closeServer hook', () => {
  // Round-37 review P2, third member of the family: the SAME listening +
  // double-failure fixture as the post-deadline rejection above, but with the
  // default 30-second timeout so the rejection beats the caller deadline. A
  // rejection that had already bound a real port is not a never-started
  // release: Vite's unwind attempts server.close() internally
  // (dist/node/chunks/node.js:26021-26043), swallows the failing closeServer
  // hook, and rethrows only the setup error, so this path can never produce
  // affirmative close evidence (the native close function is never bound).
  // The port does stop — the child proves the listener stopped accepting —
  // yet the receipt must stay unconfirmed and the owned cacheDir retained,
  // in contrast with the never-listened control above, whose release is
  // confirmed precisely because nothing ever listened.
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-early-reject-listened-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
    // Same deterministic child structure as the post-deadline rejection test
    // above: wait for the listener to become ready, wait for it to stop
    // accepting, then drive the scope close so the FINAL markers observe the
    // settled lifecycle state.
    const source = [
      "import fs from 'node:fs';",
      "import net from 'node:net';",
      "import path from 'node:path';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
      'const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;',
      'const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;',
      "const receiptStates = () => fs.readdirSync(ledger).filter(name => name.endsWith('.json'))",
      "  .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')).state);",
      "const fixtureDirs = () => fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-'));",
      'let latePort;',
      'try {',
      `  await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      '    optimizeDeps: { noDiscovery: true },',
      "    plugins: [{ name: 'controlled-early-rejecting-listening-configure-server', async configureServer(server) {",
      `      ${OBSERVE_FIXTURE_ROOT}`,
      '      await server.listen();',
      '      latePort = server.httpServer.address().port;',
      "      console.log('SETUP_LISTEN_PORT:' + latePort);",
      '      await new Promise(resolve => setTimeout(resolve, 900));',
      "      console.log('EARLY_SETUP_THROWING');",
      "      throw new Error('controlled combined setup failure');",
      "    }, closeServer() { throw new Error('controlled early close failure'); } }] });",
      "  console.log('UNEXPECTED_SETUP_SUCCESS');",
      '} catch (error) {',
      "  console.log('CAUGHT_SETUP:' + error.message);",
      '}',
      `${WAIT_LISTENER_READY}`,
      'const lateShutdownDeadline = Date.now() + 8000;',
      'while (Date.now() < lateShutdownDeadline) {',
      '  const stillOpen = await new Promise(resolve => {',
      '    const socket = net.connect({ port: latePort, host: "127.0.0.1" });',
      '    socket.once("connect", () => { socket.destroy(); resolve(true); });',
      '    socket.once("error", () => resolve(false));',
      '  });',
      '  if (!stillOpen) break;',
      '  await new Promise(resolve => setTimeout(resolve, 20));',
      '}',
      'if (Date.now() >= lateShutdownDeadline) throw new Error("listener never closed");',
      'try { await fixtureScope.close(); } catch (error) { console.log(\'SCOPE_CLOSE_FAILED:\' + error.message); }',
      "console.log('FINAL_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 15_000,
    });
    assert.equal(result.error, undefined, `child must exit on its own without leaked handles: ${result.stderr}`);
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /SETUP_LISTEN_PORT:\d+/u,
      'the hook must have bound a real port before the rejection beat the deadline');
    assert.match(result.stdout, /EARLY_SETUP_THROWING/u,
      'the rejection must materialise during the run, well inside the default deadline');
    assert.match(result.stdout, /CAUGHT_SETUP:controlled combined setup failure/u,
      'the caller must see the original setup error, not a caller-side timeout');
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    assert.doesNotMatch(result.stdout + result.stderr, /Vite fixture setup timeout exceeded/u,
      'the default deadline must not fire in this fixture at all');
    assert.doesNotMatch(result.stderr, /timed-out/u,
      'a rejection before the caller deadline must not use the post-deadline channel');
    assert.match(result.stderr, /shutdown was not confirmed/u,
      'the unconfirmed shutdown must stay visible on its own channel');
    assert.match(result.stdout, /SCOPE_CLOSE_FAILED:fixture scope did not become clean/u,
      'the scope close must refuse to confirm a shutdown whose evidence never arrived');
    assert.match(result.stdout, /FINAL_RECEIPTS:\["unconfirmed"\]/u,
      'a pre-deadline rejection after listening must never promote the receipt to released');
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\["pinvou-vite-/u,
      'without affirmative close evidence the owned cacheDir must be retained');
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'unconfirmed');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});

test('a pre-ordered configureServer hook that listens and rejects still files an unconfirmed receipt', () => {
  // Round-42 review P2, fourth member of the family: the SAME listening +
  // double-failure body as the pre-deadline rejection above, but the
  // configureServer hook is registered in the supported ObjectHook form
  // { order: 'pre', handler } (locked Vite 8.4.2 dist/node/index.d.ts:2226).
  // Vite sorts hooks by hook-level order AFTER plugin-level enforce
  // (dist/node/chunks/node.js:34608-34626), so such a hook used to run BEFORE
  // the fixture observer, whose configureServer was a plain function inside an
  // enforce:'pre' plugin: the hook below could bind a port and reject before
  // the observer attached its 'listening' handler. Vite's unwind then swallows
  // the failing closeServer hook (26037-26043) and rethrows only the setup
  // error, and the missing observation was misread as a never-started setup —
  // a released receipt and a deleted cacheDir for a shutdown nobody observed.
  // With the observer's own configureServer registered with the same
  // order:'pre' semantics ahead of every caller plugin, this fixture files an
  // unconfirmed receipt and retains the owned cacheDir, in contrast with the
  // never-listened control above; the closeServer marker proves the intended
  // cleanup failure actually ran before Vite swallowed its error.
  const tmpParent = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-vite-ordered-reject-'));
  try {
    const viteModule = new URL('./helpers/vite-fixture.mjs', import.meta.url).href;
    const scopeModule = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;
    // Same deterministic child structure as the pre-deadline rejection test
    // above: wait for the listener to become ready, wait for it to stop
    // accepting, then drive the scope close so the FINAL markers observe the
    // settled lifecycle state.
    const source = [
      "import fs from 'node:fs';",
      "import net from 'node:net';",
      "import path from 'node:path';",
      `import { createServer } from ${JSON.stringify(viteModule)};`,
      `import { fixtureScope } from ${JSON.stringify(scopeModule)};`,
      'const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;',
      'const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT;',
      "const receiptStates = () => fs.readdirSync(ledger).filter(name => name.endsWith('.json'))",
      "  .map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')).state);",
      "const fixtureDirs = () => fs.readdirSync(fixtureRoot).filter(name => name.startsWith('pinvou-vite-'));",
      'let latePort;',
      'try {',
      `  await createServer({ root: ${JSON.stringify(root)}, configFile: false, logLevel: 'silent',`,
      '    optimizeDeps: { noDiscovery: true },',
      "    plugins: [{ name: 'controlled-ordered-rejecting-configure-server',",
      "      configureServer: { order: 'pre', handler: async (server) => {",
      `        ${OBSERVE_FIXTURE_ROOT}`,
      '        await server.listen();',
      '        latePort = server.httpServer.address().port;',
      "        console.log('SETUP_LISTEN_PORT:' + latePort);",
      '        await new Promise(resolve => setTimeout(resolve, 900));',
      "        console.log('ORDERED_SETUP_THROWING');",
      "        throw new Error('controlled combined setup failure');",
      '      } },',
      "      closeServer() { console.log('CLOSE_SERVER_HOOK_RAN'); throw new Error('controlled early close failure'); } }] });",
      "  console.log('UNEXPECTED_SETUP_SUCCESS');",
      '} catch (error) {',
      "  console.log('CAUGHT_SETUP:' + error.message);",
      '}',
      `${WAIT_LISTENER_READY}`,
      'const lateShutdownDeadline = Date.now() + 8000;',
      'while (Date.now() < lateShutdownDeadline) {',
      '  const stillOpen = await new Promise(resolve => {',
      '    const socket = net.connect({ port: latePort, host: "127.0.0.1" });',
      '    socket.once("connect", () => { socket.destroy(); resolve(true); });',
      '    socket.once("error", () => resolve(false));',
      '  });',
      '  if (!stillOpen) break;',
      '  await new Promise(resolve => setTimeout(resolve, 20));',
      '}',
      'if (Date.now() >= lateShutdownDeadline) throw new Error("listener never closed");',
      'try { await fixtureScope.close(); } catch (error) { console.log(\'SCOPE_CLOSE_FAILED:\' + error.message); }',
      "console.log('FINAL_RECEIPTS:' + JSON.stringify(receiptStates()));",
      "console.log('FINAL_FIXTURE_DIRS:' + JSON.stringify(fixtureDirs()));",
    ].join('\n');
    const { env, ledger, fixtureRoot } = privateTimeoutProbeEnv(tmpParent);
    const result = spawnSync(process.execPath, ['--input-type=module', '-e', source], {
      env, encoding: 'utf8', timeout: 15_000,
    });
    assert.equal(result.error, undefined, `child must exit on its own without leaked handles: ${result.stderr}`);
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /SETUP_LISTEN_PORT:\d+/u,
      'the pre-ordered hook must have bound a real port before its rejection');
    assert.match(result.stdout, /ORDERED_SETUP_THROWING/u,
      'the rejection must materialise during the run, well inside the default deadline');
    assert.match(result.stdout, /CAUGHT_SETUP:controlled combined setup failure/u,
      'the caller must see the original setup error, not a caller-side timeout');
    assert.doesNotMatch(result.stdout, /UNEXPECTED_SETUP_SUCCESS/u);
    assert.doesNotMatch(result.stdout + result.stderr, /Vite fixture setup timeout exceeded/u,
      'the default deadline must not fire in this fixture at all');
    assert.match(result.stdout, /CLOSE_SERVER_HOOK_RAN/u,
      'the intended cleanup failure must actually run before Vite suppresses its error');
    assert.match(result.stderr, /shutdown was not confirmed/u,
      'the unconfirmed shutdown must stay visible on its own channel');
    assert.match(result.stdout, /SCOPE_CLOSE_FAILED:fixture scope did not become clean/u,
      'the scope close must refuse to confirm a shutdown whose evidence never arrived');
    assert.match(result.stdout, /FINAL_RECEIPTS:\["unconfirmed"\]/u,
      'a pre-ordered hook that listened must never let the receipt claim a released release');
    assert.match(result.stdout, /FINAL_FIXTURE_DIRS:\["pinvou-vite-/u,
      'without affirmative close evidence the owned cacheDir must be retained');
    assertTimeoutProbeCleanup({ tmpParent, ledger, fixtureRoot }, result, 'unconfirmed');
  } finally { fs.rmSync(tmpParent, OWNED_DIRECTORY_REMOVAL); }
});
