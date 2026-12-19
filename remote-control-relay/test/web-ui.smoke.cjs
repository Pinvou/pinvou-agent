#!/usr/bin/env node
/**
 * Full WebUI v2 user journey: real relay + built shared UI + simulated desktop.
 *
 * The test deliberately does not start Tauri or a model. It verifies the browser
 * boundary and the endpoint-scoped Relay protocol used by both desktop-sized and
 * mobile-sized browsers.
 *
 * exit 0 = PASS, exit 1 = FAIL, exit 2 = Chromium/puppeteer unavailable. An
 * exit 2 must be preceded by a line that starts with `SKIP:` at column 0;
 * scripts/run-user-journey-tests.sh only counts an exit 2 as skipped when that
 * line is present, and treats a bare exit 2 as a failure.
 */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const WebSocket = require('ws');

let puppeteer;
try {
  puppeteer = require('../../pinvou3-app/node_modules/puppeteer-core');
} catch (_) {
  console.error('SKIP: missing pinvou3-app/node_modules/puppeteer-core');
  process.exit(2);
}

const windowsChrome = process.platform === 'win32' ? [
  process.env.LOCALAPPDATA && path.join(process.env.LOCALAPPDATA, 'Google/Chrome/Application/chrome.exe'),
  process.env.PROGRAMFILES && path.join(process.env.PROGRAMFILES, 'Google/Chrome/Application/chrome.exe'),
  process.env['PROGRAMFILES(X86)'] && path.join(process.env['PROGRAMFILES(X86)'], 'Google/Chrome/Application/chrome.exe'),
  process.env.PROGRAMFILES && path.join(process.env.PROGRAMFILES, 'Microsoft/Edge/Application/msedge.exe'),
  process.env['PROGRAMFILES(X86)'] && path.join(process.env['PROGRAMFILES(X86)'], 'Microsoft/Edge/Application/msedge.exe'),
] : [];
const CHROME = process.env.CHROME || [
  ...windowsChrome,
  '/snap/bin/chromium',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
  '/usr/bin/google-chrome',
  '/usr/bin/google-chrome-stable',
].filter(Boolean).find(candidate => fs.existsSync(candidate));
if (!CHROME) {
  console.error('SKIP: missing chromium/chrome/edge (set CHROME to an executable path)');
  process.exit(2);
}

const relayDir = path.resolve(__dirname, '..');
const webDist = path.join(relayDir, 'web', 'dist');
const webIndex = path.join(webDist, 'index.html');
if (!fs.existsSync(webIndex)) {
  console.error('FAIL: WebUI dist is missing; run `npm --prefix pinvou3-app run build:web` first');
  process.exit(1);
}
const webPolicy = JSON.parse(fs.readFileSync(path.join(webDist, 'platform', 'web', 'access-policy.json'), 'utf8'));

// 端口在 main() 开头让 OS 分配空闲端口(见 allocatePort)。此前在 30000-39999
// 随机取值,与 Linux 临时端口段(ip_local_port_range 默认 32768 起)重叠,
// CI 上会与其它连接 EADDRINUSE 撞车。
let port = 0;
const basePath = '/pinvou3/remote';
let httpBase = '';
let wsUrl = '';
const endpointId = `endpoint_webui_${Date.now()}`;
const accessToken = `access_webui_${Date.now()}_0123456789`;
const desktopSecret = `desktop_webui_${Date.now()}_0123456789`;
const streamEpoch = `epoch_webui_${Date.now()}`;
const barrierEpoch = `${streamEpoch}_frontend_ready`;
const barrierAfterSeq = 40;
const fragment = `#endpoint=${encodeURIComponent(endpointId)}&token=${encodeURIComponent(accessToken)}`;
const results = [];
const relayHttpRequestTargets = [];
const pageErrors = [];
const browserWebSocketUrls = [];
const browserWebSocketFrames = [];
const browserProfile = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-webui-smoke-'));
let relay;
let browser;
let desktop;

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

function allocatePort() {
  return new Promise((resolve, reject) => {
    const probe = require('node:net').createServer();
    probe.once('error', reject);
    probe.listen(0, '127.0.0.1', () => {
      const { port: freePort } = probe.address();
      probe.close(() => resolve(freePort));
    });
  });
}

function record(name, pass, detail = '') {
  results.push({ name, pass });
  console.log(`${pass ? 'PASS' : 'FAIL'} ${name}${detail ? `  ${detail}` : ''}`);
  assert.ok(pass, name);
}

// Bound an in-page send promise (round-19 review minor 11): a wedged send
// leg (an evaluate that never settles) otherwise stalls the journey
// silently until the transport's 180s rpc timeout — every other wait in
// this file fails loudly at a 10s budget, so mirror that here.
const withSendBudget = (promise, label) => Promise.race([
  promise,
  new Promise((_, reject) => setTimeout(() => reject(new Error(
    `${label}: the send leg never settled within 10s (fail loudly instead of stalling the journey)`)), 10_000)),
]);

function waitForOutput(child, pattern, timeoutMs = 8_000) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`relay startup timeout: ${pattern}`)), timeoutMs);
    const onData = chunk => {
      if (!pattern.test(String(chunk))) return;
      clearTimeout(timer);
      child.stdout.off('data', onData);
      resolve();
    };
    child.stdout.on('data', onData);
    child.once('exit', code => {
      clearTimeout(timer);
      reject(new Error(`relay exited during startup: ${code}`));
    });
  });
}

function openSocket() {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(wsUrl);
    ws.once('open', () => resolve(ws));
    ws.once('error', reject);
  });
}

// The relay journey stubs a configured local model so the journeys must not
// depend on onboarding-specific navigation. The stub shapes anticipate the
// closed tree whose later sync parts ship neither a served model list nor an
// effective-config payload yet; this open tree already implements both
// commands (app/commands/settings.rs), so re-derive the stubs from the live
// commands once the sync completes. Forward-port note:
// `default_model_ref` below is likewise forward-port-only. The fields the
// exercised UI reads (models/active_model_id/requires_user_api_key/
// credential_state/env_overrides plus the local preset/loopback
// gate-avoidance semantics) match the live contract — for a keyless local
// vLLM route the live command derives requires_user_api_key=false with
// credential_state "missing", which suppresses the API-key gate twice over
// (flag off + local-model exemption); if a future UI branch reads other
// fields of these responses, complete the stubs from the real commands
// first.
const LOCAL_MODEL = {
  id: 'webui-smoke-local',
  name: 'WebUI smoke local',
  preset: 'local_vllm',
  model: 'webui-smoke-local',
  base_url: 'http://127.0.0.1:8000/v1',
  // Always-serialized SavedModel tail + ModelListItem wrappers (round-7
  // review m): the list_models row on the live wire always carries these,
  // so the stub row carries them at their live values instead of leaning
  // on undefined-reads-falsey. image_capability_override is the enum
  // default (Pinvou, snake_case); credential_state 'missing' is
  // CredentialState::Missing; readonly/system are constant false in the
  // From<SavedModel> impl; kind: Option is skipped when None and omitted
  // here on that same rule.
  image_capability_override: 'pinvou',
  credential_state: 'missing',
  has_secret: false,
  readonly: false,
  system: false,
};

function minimalRpcResult(command, args = {}) {
  switch (command) {
    case 'get_settings':
      return { theme: 'genesis', language: 'zh-Hans' };
    case 'get_app_version':
      return 'webui-smoke-v2';
    case 'list_models':
      return {
        models: [LOCAL_MODEL], active_model_id: LOCAL_MODEL.id,
        default_model_ref: { source: 'LOCAL_CONFIG', saved_model_id: LOCAL_MODEL.id },
      };
    case 'get_effective_model_config':
      // Shaped to the live wire format (EffectiveModelConfig): no id/name
      // extras the live command never serializes (r3 review minor). The
      // stub carries exactly the fields the exercised readers consume —
      // providerLabelFrom (falls through to preset/model as it does
      // against the live response), shouldShowApiKeyGate
      // (requires_user_api_key + credential_state), and the SettingsView
      // env_overrides reader (round-4 review comment fix: providerLabelFrom
      // is not the only reader); the journeys also read the saved-model
      // name/id off LOCAL_MODEL for list rendering. The live command
      // additionally serializes
      // api_key/has_secret/provider/provider_kind/vendor/endpoint_mode
      // (no skip_serializing_if); omitting them is behavior-identical for
      // every exercised read. "missing" is the truthful keyless-local
      // state (r2 review minors).
      return { model: LOCAL_MODEL.model, preset: LOCAL_MODEL.preset,
               base_url: LOCAL_MODEL.base_url, requires_user_api_key: false,
               credential_state: 'missing', env_overrides: [] };
    case 'get_backend_status':
      return { vllm_online: false, max_model_len: 32768 };
    case 'get_disabled_connectors':
      return ['smoke-roundtrip'];
    case 'web_access_list_sessions':
    case 'web_access_list_archived_sessions':
      return [];
    // Tri-mode round-12: the first turn materializes its session
    // (`web_access_create_session`) before the gated `web_access_chat`
    // send — the retired atomic `web_access_create_session_and_chat`
    // fast path remains only for the unreachable legacy submission face.
    case 'web_access_create_session':
    case 'web_access_create_session_and_chat':
      return {
        id: `session-smoke-${Date.now()}`,
        title: '新对话',
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
        message_count: 0,
        transcript_revision: 'empty-smoke-revision',
      };
    case 'web_access_upload_attachment_chunk':
      if (!args.commit) return null;
      return {
        handle: `attachment_${String(args.uploadId || 'smoke').replace(/[^A-Za-z0-9_-]/g, '_')}`,
        kind: 'text',
        basename: String(args.fileName || 'smoke.txt'),
        token_estimate: 1,
        byte_size: Number(args.total || 0),
        warning: null,
      };
    case 'get_mode_state':
      return { mode: 'yolo' };
    case 'voice_asr_status':
      return { ready: false, missing: ['desktop_component'] };
    case 'kb_model_status':
      return { installed: false, downloading: false };
    case 'web_access_list_host_files': {
      const roots = [
        { name: 'Home', path: 'C:\\Users\\smoke' },
        { name: 'C:', path: 'C:\\' },
        { name: 'D:', path: 'D:\\' },
      ];
      if (args.path === 'D:\\') {
        return {
          path: 'D:\\', parent: null, roots,
          entries: [{ name: 'report.txt', path: 'D:\\report.txt', is_dir: false, size: 12 }],
        };
      }
      return { path: 'C:\\Users\\smoke', parent: 'C:\\Users', roots, entries: [] };
    }
    case 'find_resumable_run':
    case 'get_active_persona':
    case 'get_session_model_id':
    case 'session_mounted_collection':
      return null;
    default:
      if (/^(list_|web_access_list_|kb_collection_list$|kb_documents$)/.test(command)) return [];
      if (/^(get_|read_|web_access_get_|web_access_read_)/.test(command)) return null;
      // Round-13 review: unknown WRITE commands must not silently succeed —
      // a masked `{ok:true}` default is the same masking class the round-12
      // rework fixed for `web_access_create_session` (a whitelisted but
      // unmodeled command sailed through green). Enumerate the two
      // fire-and-forget writers the journeys exercise (the send result is
      // binary-accepted and unused — doSendForAdmitted ignores it; the
      // discard is await-free cleanup); anything else is a sim gap and must
      // fail loudly, not answer ok.
      if (command === 'web_access_chat') return { ok: true };
      if (command === 'web_access_discard_attachment') return { ok: true };
      // Fire-and-forget authority-sync telemetry (post-admission, result
      // unused); surfaced by this fail-loud arm on its first run.
      if (command === 'record_authority_sync_diagnostics') return { ok: true };
      // Read-side status probes that predate the get_/read_ naming (each
      // surfaced by this arm on first run): skills availability per channel
      // and the tool inventory.
      if (/_skills_state$/.test(command)) return { ready: false };
      // Knowledge-collection reads (the singular `session_mounted_collection`
      // case above returns null; the boot snapshot plural rides the same
      // read semantics).
      if (/^session_mounted_collections?/.test(command)) return null;
      if (command === 'tool_search') return [];
      throw new Error(
        `webui smoke sim: unmodeled RPC command "${command}" — add an explicit case or a justified fire-and-forget entry`,
      );
  }
}

class SimulatedDesktop {
  constructor(ws) {
    this.ws = ws;
    this.messages = [];
    this.rpcRequests = [];
    this.leaseId = null;
    this.waiters = new Set();
    this.deferredRpc = new Map();
    ws.on('message', raw => this.onMessage(raw));
  }

  deferNextRpc(command) {
    let resolveSeen;
    let failSeen;
    const seen = new Promise((resolve, reject) => {
      resolveSeen = value => { clearTimeout(timer); resolve(value); };
      failSeen = reject;
    });
    // Bound the wait: every other wait in this file carries an explicit
    // timeout, and an unbounded `seen` is the exact round-12 hang class — a
    // regression that aborts the send closure before the command reaches the
    // desktop left the runner pending forever, so CI reported a bare
    // 25-minute job timeout instead of the failing journey. Fail loudly at
    // the same 10s budget SimulatedDesktop.waitFor uses; a resolve settles
    // first and clears the timer, and the pre-attached catch keeps an
    // unused deferred from surfacing an unhandled rejection.
    const timeoutMs = 10_000;
    let timer = setTimeout(() => failSeen(new Error(
      `${command}: the desktop never saw the deferred rpc within ${timeoutMs}ms — the send leg likely aborted before dispatch (fail loudly instead of hanging the runner)`)), timeoutMs);
    seen.catch(() => {});
    const deferred = { command, request: null, resolveSeen };
    this.deferredRpc.set(command, deferred);
    return {
      seen,
      respond: result => {
        assert.ok(deferred.request, `${command} has not reached the desktop`);
        this.respondRpc(deferred.request, true, result);
      },
      reject: (error, errorCode = 'command_failed') => {
        assert.ok(deferred.request, `${command} has not reached the desktop`);
        this.respondRpc(deferred.request, false, null, error, errorCode);
      },
    };
  }

  respondRpc(message, ok, result, error, errorCode) {
    this.send({
      type: 'rpc_response',
      lease_id: message.lease_id,
      id: message.id,
      client_request_id: message.client_request_id,
      ok,
      result,
      error,
      error_code: errorCode,
    });
  }

  onMessage(raw) {
    const message = JSON.parse(String(raw));
    this.messages.push(message);
    if (message.type === 'web_client_connected') this.leaseId = message.lease_id;
    if (message.type === 'client_ready') {
      this.send({
        type: 'desktop_snapshot',
        lease_id: message.lease_id,
        stream_epoch: message.stream_epoch || streamEpoch,
        seq: Number(message.after_seq || 0),
        snapshot: {
          desktop_connected: true,
          backend_version: 'webui-smoke-v2',
          capabilities: {
            protocol_version: 2,
            commands: webPolicy.allowed_commands,
            events: webPolicy.allowed_events,
          },
        },
      });
    }
    if (message.type === 'rpc_request') {
      this.rpcRequests.push(message);
      const deferred = this.deferredRpc.get(message.command);
      if (deferred) {
        this.deferredRpc.delete(message.command);
        deferred.request = message;
        deferred.resolveSeen(message);
      } else {
        this.respondRpc(message, true, minimalRpcResult(message.command, message.args));
      }
    }
    for (const waiter of [...this.waiters]) {
      if (!waiter.predicate(message)) continue;
      clearTimeout(waiter.timer);
      this.waiters.delete(waiter);
      waiter.resolve(message);
    }
  }

  send(message) {
    this.ws.send(JSON.stringify({ v: 2, endpoint_id: endpointId, ...message }));
  }

  waitFor(predicate, startAt = 0, timeoutMs = 10_000) {
    const found = this.messages.slice(startAt).find(predicate);
    if (found) return Promise.resolve(found);
    return new Promise((resolve, reject) => {
      const waiter = {
        predicate,
        resolve,
        timer: setTimeout(() => {
          this.waiters.delete(waiter);
          reject(new Error('timeout waiting for simulated desktop message'));
        }, timeoutMs),
      };
      this.waiters.add(waiter);
    });
  }
}

async function connectDesktop() {
  const ws = await openSocket();
  const simulated = new SimulatedDesktop(ws);
  const registered = simulated.waitFor(message => message.type === 'desktop_endpoint_registered');
  ws.send(JSON.stringify({
    v: 2,
    type: 'desktop_endpoint_register',
    endpoint_id: endpointId,
    access_token: accessToken,
    desktop_secret: desktopSecret,
  }));
  await registered;
  return simulated;
}

function observePage(page) {
  page.on('pageerror', error => pageErrors.push(error.message));
}

async function observeBrowserProtocol(page) {
  const cdp = await page.createCDPSession();
  await cdp.send('Network.enable');
  cdp.on('Network.webSocketCreated', event => {
    browserWebSocketUrls.push(String(event.url || ''));
  });
  cdp.on('Network.webSocketFrameSent', event => {
    const payload = event.response && event.response.payloadData;
    if (typeof payload !== 'string') return;
    try { browserWebSocketFrames.push(JSON.parse(payload)); } catch (_) {}
  });
}

async function installFrontendBarrierProbe(page) {
  await page.evaluateOnNewDocument((id, epoch, afterSeq) => {
    sessionStorage.setItem(`pinvou.web.cursor.${id}`, JSON.stringify({
      stream_epoch: epoch,
      after_seq: afterSeq,
    }));
    window.__webuiConnectionHistory = [];
    window.addEventListener('pinvou:web-connection', event => {
      window.__webuiConnectionHistory.push(event.detail);
    });
  }, endpointId, barrierEpoch, barrierAfterSeq);
}

// The suite pins the drawer's animated transition (properties + nonzero
// duration), and the app deliberately drops those transitions under
// prefers-reduced-motion: reduce (motion-reduce:transition-none). Pin
// no-preference on every page so a host whose OS asks for reduced motion
// cannot turn the animation records red; the reduce degenerate path has its
// own journey below.
async function pinNoMotionPreference(page) {
  await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
}

async function waitForSharedUi(page, width, height) {
  await page.waitForFunction(() => (
    window.PinvouPlatform?.kind === 'web'
      && window.PinvouPlatform.getConnectionState?.().status === 'connected'
      && window.TauriBridge?.available === true
  ), { timeout: 15_000 });
  await page.waitForFunction(() => {
    const root = document.querySelector('#root');
    return root && root.children.length > 0 && document.body.innerText.trim().length > 10;
  }, { timeout: 15_000 });
  const layout = await page.evaluate(() => ({
    viewportWidth: window.innerWidth,
    viewportHeight: window.innerHeight,
    rootWidth: Math.round(document.querySelector('#root').getBoundingClientRect().width),
    rootHeight: Math.round(document.querySelector('#root').getBoundingClientRect().height),
    scrollWidth: document.documentElement.scrollWidth,
    scripts: [...document.scripts].map(script => script.src).filter(Boolean),
    textLength: document.body.innerText.trim().length,
  }));
  assert.equal(layout.viewportWidth, width);
  assert.equal(layout.viewportHeight, height);
  assert.ok(layout.rootWidth >= width - 2, JSON.stringify(layout));
  assert.ok(layout.rootHeight >= height - 2, JSON.stringify(layout));
  assert.ok(layout.scrollWidth <= width + 4, JSON.stringify(layout));
  assert.ok(layout.scripts.some(src => /platform\/web\/bootstrap\.js(?:$|\?)/.test(src)), JSON.stringify(layout.scripts));
  assert.ok(layout.scripts.some(src => /main[^/]*\.js(?:$|\?)/.test(src)), JSON.stringify(layout.scripts));
  return layout;
}

async function main() {
  port = await allocatePort();
  httpBase = `http://127.0.0.1:${port}${basePath}/`;
  wsUrl = `ws://127.0.0.1:${port}${basePath}/ws`;
  // Instrument Node's HTTP request listener in the child process. Puppeteer's
  // high-level navigation URL intentionally preserves the document fragment,
  // although the fragment is not sent on the wire; req.url is the actual HTTP
  // request target seen by the Relay and is therefore the boundary to assert.
  const relayWrapper = [
    "const http = require('node:http');",
    "const { pathToFileURL } = require('node:url');",
    'const originalCreateServer = http.createServer;',
    'http.createServer = function (listener) {',
    '  return originalCreateServer.call(http, function (req, res) {',
    "    if (process.send) process.send({ kind: 'http_request', target: req.url || '' });",
    '    return listener(req, res);',
    '  });',
    '};',
    'import(pathToFileURL(process.argv[1]).href);',
  ].join('\n');
  relay = spawn(process.execPath, ['-e', relayWrapper, path.join(relayDir, 'server.js')], {
    cwd: relayDir,
    env: {
      ...process.env,
      PORT: String(port),
      PINVOU_REMOTE_PUBLIC_BASE_PATH: basePath,
      PINVOU_REMOTE_STATE_PATH: path.join(browserProfile, 'relay-state.json'),
      WS_AUTH_TIMEOUT_MS: '5000',
      HEARTBEAT_INTERVAL_MS: '5000',
    },
    stdio: ['ignore', 'pipe', 'pipe', 'ipc'],
  });
  relay.on('message', message => {
    if (message?.kind === 'http_request') relayHttpRequestTargets.push(String(message.target));
  });
  relay.stderr.on('data', chunk => process.stderr.write(chunk));
  await waitForOutput(relay, /pinvou remote relay listening/);

  browser = await puppeteer.launch({
    executablePath: CHROME,
    headless: 'new',
    args: ['--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check'],
    userDataDir: browserProfile,
  });

  const desktopPage = await browser.newPage();
  observePage(desktopPage);
  await observeBrowserProtocol(desktopPage);
  await installFrontendBarrierProbe(desktopPage);
  await pinNoMotionPreference(desktopPage);
  await desktopPage.setViewport({ width: 1440, height: 900, deviceScaleFactor: 1 });
  await desktopPage.goto(`${httpBase}conversations/current${fragment}`, { waitUntil: 'networkidle0' });

  await desktopPage.waitForFunction(() => (
    window.__webuiConnectionHistory?.some(item => item.status === 'desktop_offline')
  ), { timeout: 10_000 });
  const missingEndpointState = await desktopPage.evaluate(id => ({
    closedPermanently: window.PinvouWebClient?.closedPermanently,
    cursor: JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}'),
    history: window.__webuiConnectionHistory?.map(item => item.status) || [],
  }), endpointId);
  record('endpoint_not_found 不会让 Web 客户端永久失效',
    missingEndpointState.closedPermanently === false
      && missingEndpointState.history.includes('desktop_offline')
      && missingEndpointState.cursor.stream_epoch === barrierEpoch
      && missingEndpointState.cursor.after_seq === barrierAfterSeq);

  const preStateReadyReplay = await desktopPage.evaluate((id, epoch, seq) => {
    const client = window.PinvouWebClient;
    client.handleRemoteEvent({
      type: 'event',
      event: 'chat:delta',
      stream_epoch: epoch,
      seq: seq + 1,
      payload: { session_id: 'pre-state-ready-smoke', text: 'must-not-be-acked' },
    });
    return {
      frontendReady: client.frontendReady,
      stateReady: client.stateReady,
      cursor: JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}'),
    };
  }, endpointId, barrierEpoch, barrierAfterSeq);
  record('durable state 未就绪时拒绝 replay 且不推进游标',
    preStateReadyReplay.frontendReady === true
      && preStateReadyReplay.stateReady === false
      && preStateReadyReplay.cursor.stream_epoch === barrierEpoch
      && preStateReadyReplay.cursor.after_seq === barrierAfterSeq);

  desktop = await connectDesktop();
  const browserConnected = await desktop.waitFor(message => message.type === 'web_client_connected');
  const capabilityReady = await desktop.waitFor(message => (
    message.type === 'client_ready' && message.state_ready === false
  ));
  const capabilityReadyIndex = desktop.messages.indexOf(capabilityReady);
  const stateReady = await desktop.waitFor(message => (
    message.type === 'client_ready' && message.state_ready === true
  ), capabilityReadyIndex + 1);
  const recoveredConnection = await desktopPage.evaluate(() => ({
    state: window.PinvouPlatform?.getConnectionState?.().status,
    joined: window.PinvouWebClient?.joined,
    desktopOnline: window.PinvouWebClient?.desktopOnline,
  }));
  record('桌面稍后注册后，同一 Web 页面自动恢复连接',
    recoveredConnection.state === 'connected'
      && recoveredConnection.joined === true
      && recoveredConnection.desktopOnline === true);
  const connectedIndex = desktop.messages.indexOf(browserConnected);
  const stateReadyIndex = desktop.messages.indexOf(stateReady);
  const subscribedAfterCapabilities = desktop.messages.slice(capabilityReadyIndex + 1, stateReadyIndex)
    .some(message => message.type === 'event_subscribe' && message.event === 'chat:delta');
  const rpcBeforeReady = desktop.messages.slice(connectedIndex + 1, capabilityReadyIndex)
    .some(message => message.type === 'rpc_request');
  const initializationRpcBetweenBarriers = desktop.messages.slice(capabilityReadyIndex + 1, stateReadyIndex)
    .some(message => message.type === 'rpc_request' && message.command === 'web_access_list_sessions');
  const preReplayState = await desktopPage.evaluate(id => ({
    cursor: JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}'),
    chatDeltaListenerRegistered: window.PinvouWebClient?.listeners?.has('chat:delta') === true,
  }), endpointId);
  const readyEvidence = {
    browserEpoch: browserConnected.stream_epoch === barrierEpoch,
    browserCursor: browserConnected.after_seq === barrierAfterSeq,
    capabilityEpoch: capabilityReady.stream_epoch === barrierEpoch,
    capabilityCursor: capabilityReady.after_seq === barrierAfterSeq,
    capabilityBarrier: capabilityReady.state_ready === false,
    stateEpoch: stateReady.stream_epoch === barrierEpoch,
    stateCursor: stateReady.after_seq === barrierAfterSeq,
    stateBarrier: stateReady.state_ready === true,
    subscribedAfterCapabilities,
    noRpcBeforeReady: !rpcBeforeReady,
    initializationRpcBetweenBarriers,
    chatDeltaListenerRegistered: preReplayState.chatDeltaListenerRegistered,
    browserCursorUnchanged: preReplayState.cursor.after_seq === barrierAfterSeq,
  };
  const readyPassed = Object.values(readyEvidence).every(Boolean);
  if (!readyPassed) console.error('two-phase ready evidence:', readyEvidence, {
    connectedIndex,
    capabilityReadyIndex,
    stateReadyIndex,
    chatDeltaSubscriptions: desktop.messages
      .map((message, index) => ({ message, index }))
      .filter(({ message }) => message.type === 'event_subscribe' && message.event === 'chat:delta')
      .map(({ index }) => index),
  });
  record('两阶段 ready 先协商能力，durable state 就绪后才开放事件 replay', readyPassed);

  desktop.send({
    type: 'event',
    lease_id: browserConnected.lease_id,
    event: 'chat:delta',
    stream_epoch: barrierEpoch,
    seq: barrierAfterSeq + 1,
    payload: { session_id: 'frontend-ready-smoke', text: 'replayed-after-ready' },
  });
  await desktopPage.waitForFunction((id, expectedSeq) => {
    const cursor = JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}');
    return cursor.after_seq === expectedSeq;
  }, { timeout: 8_000 }, endpointId, barrierAfterSeq + 1);
  const replayedCursor = await desktopPage.evaluate(id => (
    JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}').after_seq
  ), endpointId);
  record('client_ready 后 replay 事件才推进浏览器游标',
    replayedCursor === barrierAfterSeq + 1,
    `replayedCursor=${replayedCursor} expected=${barrierAfterSeq + 1}`);

  const desktopLayout = await waitForSharedUi(desktopPage, 1440, 900);
  record('共享 WebUI 在 1440x900 电脑浏览器完整渲染', desktopLayout.textLength > 10);

  const hostPickerNavigation = await desktopPage.evaluate(async () => {
    const waitFor = async predicate => {
      for (let attempt = 0; attempt < 100; attempt += 1) {
        if (predicate()) return;
        await new Promise(resolve => setTimeout(resolve, 20));
      }
      throw new Error('host picker state timeout');
    };
    const rowNames = () => Array.from(document.querySelectorAll('.pinvou-host-picker-name'))
      .map(node => node.textContent);
    // Home 根入口的文案来自 main.jsx 注入的 PinvouHostFilePickerStrings(shared/i18n.js
    // uiPlatformMisc.hostFilePicker)。断言必须从该对象取值,不得硬编码某语言文案,
    // 否则会与页面默认语言策略或 picker 内 fallback 文本隐性耦合。
    const homeLabel = (window.PinvouHostFilePickerStrings || {}).home;
    if (!homeLabel) throw new Error('host picker strings missing localized home label');
    const pickerPromise = window.PinvouHostFilePicker.open({ multiple: true });
    await waitFor(() => document.querySelector('.pinvou-host-picker-root-button:not(:disabled)'));
    document.querySelector('.pinvou-host-picker-root-button').click();
    await waitFor(() => rowNames().includes('D:'));
    const rootNames = rowNames();
    const dDrive = Array.from(document.querySelectorAll('.pinvou-host-picker-row'))
      .find(row => row.querySelector('.pinvou-host-picker-name')?.textContent === 'D:');
    dDrive.click();
    await waitFor(() => document.querySelector('.pinvou-host-picker-path')?.textContent === 'D:\\');
    const driveNames = rowNames();
    document.querySelector('.pinvou-host-picker-toolbar .pinvou-host-picker-icon').click();
    await waitFor(() => rowNames().includes('D:'));
    const rootsAfterUp = rowNames();
    document.querySelector('.pinvou-host-picker-actions .pinvou-host-picker-button').click();
    // Bound the hand-back like every wait here: a picker whose selection
    // event never resolves must fail this journey, not hang the evaluate
    // (and with it the whole runner — the round-12 hang class).
    await Promise.race([
      pickerPromise,
      new Promise((_, reject) => setTimeout(
        () => reject(new Error('host file picker never resolved after selection')), 10_000)),
    ]);
    return { homeLabel, rootNames, driveNames, rootsAfterUp };
  });
  record('远程文件选择器动态列出盘符，盘根目录上一级返回此电脑',
    !!hostPickerNavigation.homeLabel
      && hostPickerNavigation.rootNames.includes(hostPickerNavigation.homeLabel)
      && ['C:', 'D:'].every(name => hostPickerNavigation.rootNames.includes(name))
      && hostPickerNavigation.driveNames.includes('report.txt')
      && !hostPickerNavigation.driveNames.includes('C:')
      && hostPickerNavigation.rootsAfterUp.includes(hostPickerNavigation.homeLabel)
      && ['C:', 'D:'].every(name => hostPickerNavigation.rootsAfterUp.includes(name)),
    JSON.stringify(hostPickerNavigation));

  const joinFrames = browserWebSocketFrames.filter(message => message.type === 'web_client_join');
  const v2ClientFrames = browserWebSocketFrames.filter(message => (
    message.type === 'web_client_join' || message.lease_id
  ));
  record('Web 客户端所有已发送协议帧都显式携带 v2',
    v2ClientFrames.length > 0 && v2ClientFrames.every(message => message.v === 2));
  record('v2 Web join 只携带 access_token，不携带 desktop_secret',
    joinFrames.length >= 2 && joinFrames.every(message => (
      message.v === 2
        && message.endpoint_id === endpointId
        && message.access_token === accessToken
        && !Object.hasOwn(message, 'desktop_secret')
        && !Object.hasOwn(message, 'session_id')
        && !Object.hasOwn(message, 'room_id')
    )));
  // The web build strips platform/tauri/ bridge scripts at build time
  // (conditional platform scripts in vite.config.mjs), so the page must load
  // the web bridge set and must not request any tauri-side script at all.
  const exactFixedAssets = [
    `${basePath}/platform/web/bootstrap.js`,
    `${basePath}/platform/web/access-policy.json`,
  ];
  record('extensionless SPA 深链仍连接固定 base WebSocket 并加载固定资源',
    browserWebSocketUrls.length >= 2
      && browserWebSocketUrls.every(url => url === wsUrl)
      && exactFixedAssets.every(target => relayHttpRequestTargets.includes(target))
      && !relayHttpRequestTargets.some(target => target.includes('/platform/tauri/'))
      && !relayHttpRequestTargets.some(target => target.includes('/conversations/current/web-')),
    `${browserWebSocketUrls.join(', ')} | ${exactFixedAssets.join(', ')}`);

  const firstLease = desktop.leaseId;
  const takeoverStart = desktop.messages.length;
  const mobilePage = await browser.newPage();
  observePage(mobilePage);
  await pinNoMotionPreference(mobilePage);
  await mobilePage.setViewport({ width: 390, height: 844, deviceScaleFactor: 1 });
  await mobilePage.goto(`${httpBase}${fragment}`, { waitUntil: 'networkidle0' });
  const secondConnected = await desktop.waitFor(
    message => message.type === 'web_client_connected' && message.lease_id !== firstLease,
    takeoverStart,
  );
  const mobileLayout = await waitForSharedUi(mobilePage, 390, 844);
  record('同一共享 WebUI 在 390x844 手机浏览器无横向溢出', mobileLayout.scrollWidth <= 394);

  // 移动壳层：紧凑视口应呈现顶栏 + 4 个底部 Tab，侧栏窄轨完全让出横向空间。
  const mobileShell = await mobilePage.evaluate(() => {
    const rect = (selector) => {
      const node = document.querySelector(selector);
      if (!node) return null;
      const r = node.getBoundingClientRect();
      return { bottom: r.bottom, visible: r.height > 0 && r.width > 0 };
    };
    const sidebar = document.querySelector('[data-testid="app-sidebar"]');
    // 抽屉常驻挂载，关闭时 translateX(-100%) 滑出视口并 visibility:hidden，
    // 因此「隐藏」判据是滑出视口（右缘 ≤ 0）或 visibility，而不是 width === 0。
    // 元素缺失不算「隐藏」：直接让断言变红，钉住常驻挂载本身。
    const sidebarRect = sidebar ? sidebar.getBoundingClientRect() : null;
    const scrim = document.querySelector('[data-testid="mobile-navigation-close"]');
    const scrimCs = scrim ? getComputedStyle(scrim) : null;
    return {
      topBar: rect('[data-testid="mobile-top-bar"]'),
      tabBar: rect('[data-testid="mobile-tab-bar"]'),
      tabCount: document.querySelectorAll('[data-testid="mobile-tab-bar"] button').length,
      sidebarHidden: !!sidebar && (sidebarRect.right <= 0
        || getComputedStyle(sidebar).visibility === 'hidden'),
      scrimClosed: scrim && scrimCs ? {
        opacity: scrimCs.opacity,
        pointerEvents: scrimCs.pointerEvents,
        ariaHidden: scrim.getAttribute('aria-hidden'),
        tabIndex: scrim.tabIndex,
      } : null,
    };
  });
  record('390x844 呈现移动壳层：顶栏 + 底部 Tab，侧栏窄轨隐藏',
    !!(mobileShell.topBar && mobileShell.topBar.visible)
      && !!(mobileShell.tabBar && mobileShell.tabBar.visible)
      && mobileShell.tabBar.bottom <= 845
      && mobileShell.tabCount === 4
      && mobileShell.sidebarHidden,
    JSON.stringify(mobileShell));
  // 关闭态背板必须完全不可达：透明 + 穿透 + 移出无障碍树和焦点序。背板是
  // 常驻挂载的全屏按钮，门控回归（改回 isSidebarOpen 或丢掉 opacity-0/
  // pointer-events-none/aria-hidden/tabIndex）会在这里变红。
  record('手机抽屉关闭态背板不可达（透明+穿透+aria-hidden+tabIndex=-1）',
    !!mobileShell.scrimClosed
      && mobileShell.scrimClosed.opacity === '0'
      && mobileShell.scrimClosed.pointerEvents === 'none'
      && mobileShell.scrimClosed.ariaHidden === 'true'
      && mobileShell.scrimClosed.tabIndex === -1,
    JSON.stringify(mobileShell.scrimClosed));

  const mobileComposerGap = await mobilePage.evaluate(() => {
    const disclaimer = document.querySelector('[data-testid="chat-disclaimer"]')?.getBoundingClientRect();
    const tabBar = document.querySelector('[data-testid="mobile-tab-bar"]')?.getBoundingClientRect();
    return disclaimer && tabBar ? {
      disclaimerBottom: disclaimer.bottom,
      tabTop: tabBar.top,
      gap: tabBar.top - disclaimer.bottom,
    } : null;
  });
  record('手机输入区免责声明紧邻底部 Tab，不重复保留桌面端大底距',
    !!mobileComposerGap && mobileComposerGap.gap >= 0 && mobileComposerGap.gap <= 24,
    JSON.stringify(mobileComposerGap));

  const compactViewportLock = await mobilePage.evaluate(async () => {
    const root = document.querySelector('[data-testid="app-root"]');
    const composer = document.querySelector('[data-testid="chat-composer-wrap"] textarea');
    composer.focus();
    document.documentElement.scrollTop = 320;
    document.body.scrollTop = 320;
    await new Promise(resolve => setTimeout(resolve, 180));
    const rootRect = root.getBoundingClientRect();
    const composerRect = composer.getBoundingClientRect();
    return {
      rootPosition: getComputedStyle(root).position,
      rootTop: rootRect.top,
      rootBottom: rootRect.bottom,
      composerBottom: composerRect.bottom,
      scrollY: window.scrollY,
      documentOverflow: getComputedStyle(document.documentElement).overflow,
      bodyPosition: getComputedStyle(document.body).position,
    };
  });
  // Chromium 不会弹出真机软键盘，用缩短 visual viewport 模拟键盘占据屏幕下半部。
  await mobilePage.setViewport({ width: 390, height: 520, deviceScaleFactor: 1 });
  await mobilePage.waitForFunction(() => (
    document.querySelector('[data-testid="app-root"]')?.getBoundingClientRect().bottom <= 521
  ), { timeout: 5_000 });
  const compactKeyboardViewport = await mobilePage.evaluate(() => {
    const rootRect = document.querySelector('[data-testid="app-root"]').getBoundingClientRect();
    const composerRect = document.querySelector('[data-testid="chat-composer-wrap"]').getBoundingClientRect();
    return {
      rootTop: rootRect.top,
      rootBottom: rootRect.bottom,
      composerTop: composerRect.top,
      composerBottom: composerRect.bottom,
      scrollY: window.scrollY,
    };
  });
  await mobilePage.setViewport({ width: 390, height: 844, deviceScaleFactor: 1 });
  await mobilePage.waitForFunction(() => (
    document.querySelector('[data-testid="app-root"]')?.getBoundingClientRect().bottom >= 843
  ), { timeout: 5_000 });
  record('手机输入框聚焦时锁定文档滚动，应用与输入框不会被 Safari 推出可视区',
    compactViewportLock.rootPosition === 'fixed'
      && compactViewportLock.rootTop >= -1
      && compactViewportLock.rootBottom <= 845
      && compactViewportLock.composerBottom <= compactViewportLock.rootBottom
      && compactViewportLock.scrollY === 0
      && compactViewportLock.documentOverflow === 'hidden'
      && compactViewportLock.bodyPosition === 'fixed'
      && compactKeyboardViewport.rootTop >= -1
      && compactKeyboardViewport.rootBottom <= 521
      && compactKeyboardViewport.composerTop >= 0
      && compactKeyboardViewport.composerBottom <= compactKeyboardViewport.rootBottom
      && compactKeyboardViewport.scrollY === 0,
    JSON.stringify({ initial: compactViewportLock, keyboard: compactKeyboardViewport }));

  await mobilePage.click('[data-testid="mobile-tab-more"]');
  await mobilePage.waitForSelector('[data-testid="mobile-more-sheet"]', { timeout: 5_000 });
  const moreItems = await mobilePage.evaluate(() => (
    Array.from(document.querySelectorAll('[data-testid="mobile-more-sheet"] button'))
      .map(node => node.getAttribute('data-testid'))
  ));
  record('「更多」底部面板承载设置/搜索等次级入口',
    moreItems.includes('mobile-more-settings') && moreItems.includes('mobile-more-search'),
    moreItems.join(','));
  await mobilePage.click('[data-testid="mobile-more-settings"]');
  await mobilePage.waitForSelector('[data-testid="settings-dialog"]', { timeout: 5_000 });
  const mobileSettingsLayout = await mobilePage.evaluate(() => {
    const bounds = (selector) => {
      const node = document.querySelector(selector);
      const rect = node && node.getBoundingClientRect();
      return rect && { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width };
    };
    const segment = document.querySelector('[data-testid="settings-segmented"]');
    const segmentButtons = segment ? Array.from(segment.querySelectorAll('button')).map((node) => {
      const rect = node.getBoundingClientRect();
      return { left: rect.left, right: rect.right, top: rect.top, width: rect.width };
    }) : [];
    return {
      viewport: document.documentElement.clientWidth,
      dialog: bounds('[data-testid="settings-dialog"]'),
      nav: bounds('[data-testid="settings-nav"]'),
      content: bounds('[data-testid="settings-content"]'),
      segment: bounds('[data-testid="settings-segmented"]'),
      segmentButtons,
      scrollWidth: document.documentElement.scrollWidth,
    };
  });
  record('手机设置页使用顶部分类 + 单列正文，分段选项同排且不溢出',
    !!mobileSettingsLayout.dialog
      && !!mobileSettingsLayout.nav
      && !!mobileSettingsLayout.content
      && mobileSettingsLayout.nav.bottom <= mobileSettingsLayout.content.top + 1
      && mobileSettingsLayout.content.width >= mobileSettingsLayout.dialog.width - 2
      && mobileSettingsLayout.segmentButtons.length >= 2
      && mobileSettingsLayout.segmentButtons.every(button => button.width >= 60)
      && mobileSettingsLayout.segmentButtons.every(button => button.right <= mobileSettingsLayout.viewport)
      && mobileSettingsLayout.scrollWidth <= mobileSettingsLayout.viewport + 4,
    JSON.stringify(mobileSettingsLayout));
  await mobilePage.click('[data-testid="settings-close"]');
  await mobilePage.waitForFunction(
    () => !document.querySelector('[data-testid="settings-dialog"]'),
    { timeout: 5_000 },
  );

  await mobilePage.click('[data-testid="mobile-navigation-open"]');
  // 抽屉是常驻挂载的滑入动画：width 恒为 280，必须等滑入完成（左缘归位且可见）
  // 再量取几何信息，否则会采到动画中间态。
  await mobilePage.waitForFunction(
    () => {
      const sidebar = document.querySelector('[data-testid="app-sidebar"]');
      return !!sidebar
        && getComputedStyle(sidebar).visibility === 'visible'
        && sidebar.getBoundingClientRect().left >= 0;
    },
    { timeout: 5_000 },
  );
  const mobileSidebarLayout = await mobilePage.evaluate(() => {
    const sidebar = document.querySelector('[data-testid="app-sidebar"]');
    const rect = sidebar.getBoundingClientRect();
    const sidebarCs = getComputedStyle(sidebar);
    const scrim = document.querySelector('[data-testid="mobile-navigation-close"]');
    const scrimCs = scrim ? getComputedStyle(scrim) : null;
    // 过渡钉扎用的判据：时长取逗号分段里的最大值（0 = 瞬切，动画已被删）。
    const maxDuration = (cs) => cs.transitionDuration.split(',')
      .reduce((max, value) => Math.max(max, parseFloat(value) || 0), 0);
    const primaryNav = document.querySelector('[data-testid="sidebar-primary-nav"]');
    const primaryRect = primaryNav && primaryNav.getBoundingClientRect();
    const navButtons = primaryNav ? Array.from(primaryNav.querySelectorAll(':scope > div')).map((node) => {
      const buttonRect = node.getBoundingClientRect();
      return { top: buttonRect.top, bottom: buttonRect.bottom, height: buttonRect.height };
    }) : [];
    const recents = document.querySelector('[data-testid="sidebar-recents"]');
    const recentsRect = recents && recents.getBoundingClientRect();
    const barRect = (selector) => {
      const node = document.querySelector(selector);
      return node ? { top: node.getBoundingClientRect().top, bottom: node.getBoundingClientRect().bottom } : null;
    };
    return {
      viewport: document.documentElement.clientWidth,
      width: rect.width,
      top: rect.top,
      bottom: rect.bottom,
      topBar: barRect('[data-testid="mobile-top-bar"]'),
      tabBar: barRect('[data-testid="mobile-tab-bar"]'),
      rightGap: document.documentElement.clientWidth - rect.right,
      primaryBottom: primaryRect ? primaryRect.bottom : null,
      recentsTop: recentsRect ? recentsRect.top : null,
      navButtons,
      drawerTransition: {
        property: sidebarCs.transitionProperty,
        maxDurationSeconds: maxDuration(sidebarCs),
      },
      scrimOpen: scrim && scrimCs ? {
        opacity: scrimCs.opacity,
        pointerEvents: scrimCs.pointerEvents,
        ariaHidden: scrim.getAttribute('aria-hidden'),
        transitionProperty: scrimCs.transitionProperty,
        maxDurationSeconds: maxDuration(scrimCs),
      } : null,
    };
  });
  record('手机会话抽屉压缩顶部导航高度，为任务列表留出纵向空间',
    mobileSidebarLayout.width <= 281
      && mobileSidebarLayout.navButtons.length >= 7
      && mobileSidebarLayout.navButtons.every(button => button.height <= 41)
      && mobileSidebarLayout.primaryBottom <= 400
      && mobileSidebarLayout.recentsTop <= 405,
    JSON.stringify(mobileSidebarLayout));
  // 全高断言：抽屉上下缘必须至少包住顶栏上缘与底部 Tab 下缘（与 env() 安全区
  // 取值无关），重新引入 top:48/bottom:56 夹层会让该断言变红。
  record('手机会话抽屉全高覆盖顶栏与底部 Tab',
    !!mobileSidebarLayout.topBar
      && !!mobileSidebarLayout.tabBar
      && mobileSidebarLayout.top <= mobileSidebarLayout.topBar.top
      && mobileSidebarLayout.bottom >= mobileSidebarLayout.tabBar.bottom,
    JSON.stringify(mobileSidebarLayout));
  // 动画钉扎：抽屉与背板必须声明真实过渡（时长>0，属性覆盖 transform/
  // visibility/opacity）。端点等待区分不了「有动画」和「瞬切」——删掉过渡
  // （transition:none 或去掉类）的回归只有这里能拦住。
  record('手机抽屉与背板声明滑入/淡入过渡（时长>0 且属性覆盖）',
    mobileSidebarLayout.drawerTransition.maxDurationSeconds > 0
      && (mobileSidebarLayout.drawerTransition.property === 'all'
        || (mobileSidebarLayout.drawerTransition.property.includes('transform')
          && mobileSidebarLayout.drawerTransition.property.includes('visibility')))
      && !!mobileSidebarLayout.scrimOpen
      && mobileSidebarLayout.scrimOpen.maxDurationSeconds > 0
      && (mobileSidebarLayout.scrimOpen.transitionProperty === 'all'
        || mobileSidebarLayout.scrimOpen.transitionProperty.includes('opacity'))
      && mobileSidebarLayout.scrimOpen.opacity === '1'
      && mobileSidebarLayout.scrimOpen.pointerEvents === 'auto'
      && mobileSidebarLayout.scrimOpen.ariaHidden === 'false',
    JSON.stringify({ drawer: mobileSidebarLayout.drawerTransition, scrim: mobileSidebarLayout.scrimOpen }));
  // 关闭走真实指针点击：x=370 在 280px 抽屉右侧 90px 处，只会命中背板（抽屉
  // 居左覆盖 0–280）。真实事件会把焦点交给背板按钮——合成 DOM .click() 不迁移
  // 焦点，测不出「焦点滞留 aria-hidden 按钮」这类回归。
  await mobilePage.mouse.click(370, 400);
  // 关闭是 300ms 滑出动画：visibility 在过渡末尾才翻为 hidden，等它落定。
  // 元素缺失不再视为满足：条件卸载回归会在此超时变红（钉住常驻挂载）。
  await mobilePage.waitForFunction(
    () => {
      const sidebar = document.querySelector('[data-testid="app-sidebar"]');
      return !!sidebar && getComputedStyle(sidebar).visibility === 'hidden';
    },
    { timeout: 5_000 },
  );
  const scrimFocus = await mobilePage.evaluate(() => {
    const scrim = document.querySelector('[data-testid="mobile-navigation-close"]');
    const active = document.activeElement;
    return {
      activeTag: active ? active.tagName : null,
      activeIsScrim: active === scrim,
      activeAriaHidden: active && active.getAttribute ? active.getAttribute('aria-hidden') : null,
    };
  });
  // 关抽屉后焦点不得滞留在已 aria-hidden 的隐形按钮上：真实指针点击会聚焦
  // 背板，onClick 先 blur 再关，让焦点落回 body（ARIA 禁止 aria-hidden 命中
  // 焦点元素）。
  record('手机抽屉关闭后焦点不滞留在背板按钮',
    !scrimFocus.activeIsScrim && scrimFocus.activeAriaHidden !== 'true',
    JSON.stringify(scrimFocus));

  // Reduced-motion 合同（评审 P2）：宿主 OS 可以要求 reduce，应用据此通过
  // motion-reduce:transition-none 让抽屉/背板两层退出过渡——上方动画钉扎记录
  // 之所以要在 no-preference 下跑，就是因为「无过渡」本身是这里的正确行为。
  // 这段在同一条 mobilePage 上显式 emulate reduce，钉住退化路径：过渡属性必须
  // 变为 none（删掉应用的 motion-reduce 支持会在这里变红），且开/关抽屉仍然
  // 即时可用。注意 reduce 下 transitionDuration 仍报 0.3s（属性为 none 时
  // 不生效），所以判据只能落在 transition-property 上。结束后恢复
  // no-preference，后续旅程与宿主偏好解耦的语义不变。
  await mobilePage.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
  await mobilePage.click('[data-testid="mobile-navigation-open"]');
  await mobilePage.waitForFunction(
    () => {
      const sidebar = document.querySelector('[data-testid="app-sidebar"]');
      return !!sidebar
        && getComputedStyle(sidebar).visibility === 'visible'
        && sidebar.getBoundingClientRect().left >= 0;
    },
    { timeout: 5_000 },
  );
  const reducedOpen = await mobilePage.evaluate(() => {
    const sidebar = document.querySelector('[data-testid="app-sidebar"]');
    const scrim = document.querySelector('[data-testid="mobile-navigation-close"]');
    const scrimCs = scrim ? getComputedStyle(scrim) : null;
    return {
      drawerProperty: getComputedStyle(sidebar).transitionProperty,
      scrim: scrim && scrimCs ? {
        opacity: scrimCs.opacity,
        pointerEvents: scrimCs.pointerEvents,
        ariaHidden: scrim.getAttribute('aria-hidden'),
        property: scrimCs.transitionProperty,
      } : null,
    };
  });
  record('prefers-reduced-motion 下抽屉与背板退出过渡（property=none）且开抽屉仍可用',
    reducedOpen.drawerProperty === 'none'
      && !!reducedOpen.scrim
      && reducedOpen.scrim.property === 'none'
      && reducedOpen.scrim.opacity === '1'
      && reducedOpen.scrim.pointerEvents === 'auto'
      && reducedOpen.scrim.ariaHidden === 'false',
    JSON.stringify(reducedOpen));
  await mobilePage.mouse.click(370, 400);
  await mobilePage.waitForFunction(
    () => {
      const sidebar = document.querySelector('[data-testid="app-sidebar"]');
      return !!sidebar && getComputedStyle(sidebar).visibility === 'hidden';
    },
    { timeout: 5_000 },
  );
  const reducedClosed = await mobilePage.evaluate(() => {
    const scrim = document.querySelector('[data-testid="mobile-navigation-close"]');
    const scrimCs = scrim ? getComputedStyle(scrim) : null;
    return scrim && scrimCs ? {
      opacity: scrimCs.opacity,
      pointerEvents: scrimCs.pointerEvents,
      ariaHidden: scrim.getAttribute('aria-hidden'),
      tabIndex: scrim.tabIndex,
    } : null;
  });
  record('prefers-reduced-motion 下关抽屉仍即时生效且背板不可达',
    !!reducedClosed
      && reducedClosed.opacity === '0'
      && reducedClosed.pointerEvents === 'none'
      && reducedClosed.ariaHidden === 'true'
      && reducedClosed.tabIndex === -1,
    JSON.stringify(reducedClosed));
  await mobilePage.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);

  await mobilePage.waitForSelector('[data-testid="chat-greeting"]', { timeout: 5_000 });

  const compactGreeting = await mobilePage.evaluate(() => {
    const node = document.querySelector('[data-testid="chat-greeting"]');
    if (!node) return null;
    const style = getComputedStyle(node);
    const rect = node.getBoundingClientRect();
    return { fontSize: parseFloat(style.fontSize), height: rect.height };
  });
  record('手机欢迎语使用紧凑字号且不会产生桌面字号的孤行',
    !!compactGreeting && compactGreeting.fontSize <= 32 && compactGreeting.height < 90,
    JSON.stringify(compactGreeting));

  await mobilePage.click('[data-testid="composer-tool-menu-trigger"]');
  await mobilePage.waitForSelector('[data-testid="composer-tool-menu"]', { timeout: 5_000 });
  const toolMenuBounds = await mobilePage.evaluate(() => {
    const node = document.querySelector('[data-testid="composer-tool-menu"]');
    const trigger = document.querySelector('[data-testid="composer-tool-menu-trigger"]');
    const rect = node.getBoundingClientRect();
    const triggerRect = trigger.getBoundingClientRect();
    return {
      left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, width: rect.width,
      parent: node.parentElement === document.body,
      triggerTop: triggerRect.top,
      viewport: document.documentElement.clientWidth,
      viewportH: document.documentElement.clientHeight,
    };
  });
  record('手机工具菜单始终完整落在视口安全边距内',
    toolMenuBounds.left >= 11 && toolMenuBounds.right <= toolMenuBounds.viewport - 11,
    JSON.stringify(toolMenuBounds));
  // 垂直锚定回归：菜单必须 portal 到 <body>（脱离 composer 的 backdrop-filter 包含块），
  // 底边紧贴触发按钮上方（约 8px 间距）、整体落在视口内，防止「跳得太高」重现。
  record('手机工具菜单 portal 到 body 并锚定在触发按钮上方',
    toolMenuBounds.parent === true
      && toolMenuBounds.top >= 11
      && toolMenuBounds.bottom <= toolMenuBounds.triggerTop
      && toolMenuBounds.triggerTop - toolMenuBounds.bottom <= 16,
    JSON.stringify(toolMenuBounds));
  await mobilePage.evaluate(() => document.querySelector('[data-testid="composer-tool-menu-trigger"]').click());
  await desktopPage.waitForFunction(() => (
    window.PinvouPlatform?.getConnectionState?.().status === 'replaced'
  ), { timeout: 8_000 });
  record('新 Web 客户端接管唯一 endpoint lease', secondConnected.lease_id !== firstLease);

  const roundtripStart = desktop.rpcRequests.length;
  const rpcResult = await mobilePage.evaluate(() => window.__TAURI__.core.invoke('get_disabled_connectors'));
  const explicitRpc = desktop.rpcRequests.slice(roundtripStart)
    .find(message => message.command === 'get_disabled_connectors');
  record('WebUI RPC 经真实 Relay 往返并携带幂等请求 ID',
    rpcResult?.[0] === 'smoke-roundtrip'
      && explicitRpc?.id
      && explicitRpc.client_request_id === explicitRpc.id);

  // Tri-mode round-12: the first-turn wire contract is materialize-then-gate
  // — `web_access_create_session` materializes the draft (applying the lane
  // default), then `web_access_chat` carries the gated first turn through
  // doSendFor. The retired atomic create-and-chat fast path (its
  // `first_turn_` request-id vocabulary and its failed-bubble retry button)
  // is gone from the production send path; these scenarios follow the live
  // sequence, and a rejected send now removes the optimistic bubble and
  // posts a turn-error notice (retrying means sending again with a fresh
  // request id).
  const createSessionCommand = 'web_access_create_session';
  const chatSendCommand = 'web_access_chat';
  const optimisticText = '首条消息立即显示测试';
  const firstTurnPayload = `${optimisticText}\n\n---\nPinvou 场景路由测试`;
  const deferredMaterialize = desktop.deferNextRpc(createSessionCommand);
  const deferredFirstTurn = desktop.deferNextRpc(chatSendCommand);
  // The live sendMessage awaits materialization inline (no optimistic
  // early return like the retired fast path), so the send promise must not
  // be awaited before the deferred desktop responses land.
  const firstTurnSend = mobilePage.evaluate(
    ({ text, payload }) => window.TauriBridge.chat.sendMessage(text, { pinvouPayloadText: payload }),
    { text: optimisticText, payload: firstTurnPayload },
  );
  const materializeRequest = await deferredMaterialize.seen;
  record('WebUI 新对话首条消息先物化会话',
    materializeRequest.command === createSessionCommand);
  const optimisticSessionId = 'session-optimistic-smoke';
  deferredMaterialize.respond({
    id: optimisticSessionId,
    title: '新对话',
    created_at: new Date().toISOString(),
    updated_at: new Date().toISOString(),
    message_count: 0,
    transcript_revision: 'empty-optimistic-revision',
  });
  // The optimistic bubble renders once the session exists (the
  // materialization leg itself has no UI trace, and the live send path
  // adds no delivery badge) but before the desktop answers the gated
  // chat admission.
  await mobilePage.waitForFunction(text => (
    document.body.innerText.includes(text)
      && !document.querySelector('[data-testid="chat-greeting"]')
  ), { timeout: 5_000 }, optimisticText);
  const firstTurnRequest = await deferredFirstTurn.seen;
  record('WebUI 物化后受门发送携带原 payload 与新会话 id',
    firstTurnRequest.command === chatSendCommand
      && firstTurnRequest.args?.message === firstTurnPayload
      && firstTurnRequest.args?.sessionId === optimisticSessionId);
  deferredFirstTurn.respond({});
  desktop.send({
    type: 'event',
    lease_id: desktop.leaseId,
    event: 'chat:user_message',
    stream_epoch: streamEpoch,
    seq: 1,
    payload: {
      session_id: optimisticSessionId,
      content: optimisticText,
      operation: 'append',
      base_transcript_revision: 'empty-optimistic-revision',
    },
  });
  await withSendBudget(firstTurnSend, 'first turn send');
  // The authoritative event lands the user item without a delivery badge on
  // the live send path — acceptance is observable as the bubble in the
  // now-active session.
  await mobilePage.waitForFunction((sessionId, text) => (
    window.TauriBridge.state.get('sessions').activeSessionId === sessionId
      && document.body.innerText.includes(text)
  ), { timeout: 5_000 }, optimisticSessionId, optimisticText);
  await mobilePage.waitForFunction(id => {
    const cursor = JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}');
    return cursor.after_seq === 1;
  }, { timeout: 5_000 }, endpointId);
  const optimisticUserCount = await mobilePage.evaluate(() => (
    window.TauriBridge.state.get('chat').chatItems.filter(item => item && item.type === 'user').length
  ));
  record('首条消息回执事件不会重复插入用户气泡', optimisticUserCount === 1);

  await mobilePage.evaluate(() => window.TauriBridge.sessions.createNewSession());
  await mobilePage.waitForSelector('[data-testid="chat-greeting"]', { timeout: 5_000 });
  const failedText = '首条消息失败重试测试';
  const deferredMaterialize2 = desktop.deferNextRpc(createSessionCommand);
  const deferredFailure = desktop.deferNextRpc(chatSendCommand);
  const failedSend = mobilePage.evaluate(text => window.TauriBridge.chat.sendMessage(text), failedText);
  const materializeRequest2 = await deferredMaterialize2.seen;
  const failedSessionId = 'session-failed-smoke';
  deferredMaterialize2.respond({
    id: failedSessionId,
    title: '新对话',
    created_at: new Date().toISOString(),
    updated_at: new Date().toISOString(),
    message_count: 0,
    transcript_revision: 'empty-failed-revision',
  });

  const failedRequest = await deferredFailure.seen;

  // The previous Session may still stream while the second draft waits for
  // its gated chat admission. Its background event must not replace the
  // visible draft working set with a fresh empty buffer. (The chat RPC
  // arriving proves the optimistic item already rendered.)
  desktop.send({
    type: 'event',
    lease_id: desktop.leaseId,
    event: 'chat:delta',
    stream_epoch: streamEpoch,
    seq: 2,
    payload: { session_id: optimisticSessionId, text: 'late-previous-session-delta' },
  });
  await mobilePage.waitForFunction(id => {
    const cursor = JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}');
    return cursor.after_seq === 2;
  }, { timeout: 5_000 }, endpointId);
  const preservedSecondDraft = await mobilePage.evaluate(text => {
    const sessions = window.TauriBridge.state.get('sessions');
    const chat = window.TauriBridge.state.get('chat');
    return {
      activeSessionId: sessions.activeSessionId,
      userTexts: chat.chatItems
        .filter(item => item && item.type === 'user')
        .map(item => item.text),
      greeting: !!document.querySelector('[data-testid="chat-greeting"]'),
      expectedText: text,
    };
  }, failedText);
  record('旧会话迟到事件不会清空第二个新对话的乐观消息',
    preservedSecondDraft.activeSessionId === failedSessionId
      && preservedSecondDraft.userTexts.includes(failedText)
      && !preservedSecondDraft.greeting,
    JSON.stringify(preservedSecondDraft));

  // Rejection under the materialize-then-gate contract: the optimistic
  // bubble is removed and a turn-error notice is posted.
  deferredFailure.reject('simulated first-turn rejection', 'command_failed');
  await withSendBudget(failedSend.catch(() => {}), 'failed send');
  await mobilePage.waitForFunction(text => (
    document.body.innerText.includes('simulated first-turn rejection')
      && !document.body.innerText.includes(text)
  ), { timeout: 5_000 }, failedText);
  record('WebUI 受拒发送移除乐观气泡并落错误通告',
    failedRequest.args?.sessionId === failedSessionId);

  const deferredRetry = desktop.deferNextRpc(chatSendCommand);
  const retrySend = mobilePage.evaluate(text => window.TauriBridge.chat.sendMessage(text), failedText);
  const retryRequest = await deferredRetry.seen;
  deferredRetry.respond({});
  desktop.send({
    type: 'event',
    lease_id: desktop.leaseId,
    event: 'chat:user_message',
    stream_epoch: streamEpoch,
    seq: 3,
    payload: {
      session_id: failedSessionId,
      content: failedText,
      operation: 'append',
      base_transcript_revision: 'empty-failed-revision',
    },
  });
  await withSendBudget(retrySend.catch(() => {}), 'retry send');
  await mobilePage.waitForFunction((sessionId, text) => (
    window.TauriBridge.state.get('sessions').activeSessionId === sessionId
      && document.body.innerText.includes(text)
  ), { timeout: 5_000 }, failedSessionId, failedText);
  record('重试发送携带全新幂等请求 ID 且落入同一会话',
    retryRequest.client_request_id !== failedRequest.client_request_id
      && retryRequest.args?.sessionId === failedSessionId);

  await mobilePage.evaluate(() => window.TauriBridge.sessions.createNewSession());
  await mobilePage.evaluate(async () => {
    const file = new File(['remove-me'], 'remove-me.txt', { type: 'text/plain' });
    await window.TauriBridge.attachments.uploadDeviceFiles([file]);
  });
  await mobilePage.waitForFunction(() => (
    window.TauriBridge.state.get('chat').attachments.some(attachment => attachment.status === 'ready')
  ), { timeout: 5_000 });
  const discardStart = desktop.messages.length;
  const removedHandle = await mobilePage.evaluate(() => {
    const attachment = window.TauriBridge.state.get('chat').attachments
      .find(candidate => candidate.status === 'ready');
    window.TauriBridge.attachments.removeAttachment(attachment.id);
    return attachment.result.handle;
  });
  const discardRequest = await desktop.waitFor(message => (
    message.type === 'rpc_request'
      && message.command === 'web_access_discard_attachment'
  ), discardStart, 5_000);
  record('移除已上传附件会立即释放桌面端句柄',
    discardRequest.args?.handle === removedHandle
      && await mobilePage.evaluate(() => window.TauriBridge.state.get('chat').attachments.length === 0));

  await mobilePage.evaluate(async () => {
    const file = new File(['consumed'], 'consumed.txt', { type: 'text/plain' });
    await window.TauriBridge.attachments.uploadDeviceFiles([file]);
  });
  await mobilePage.waitForFunction(() => (
    window.TauriBridge.state.get('chat').attachments.some(attachment => attachment.status === 'ready')
  ), { timeout: 5_000 });
  const consumedHandle = await mobilePage.evaluate(() => (
    window.TauriBridge.state.get('chat').attachments
      .find(attachment => attachment.status === 'ready').result.handle
  ));
  const deferredBackgroundMaterialize = desktop.deferNextRpc(createSessionCommand);
  const deferredBackgroundSuccess = desktop.deferNextRpc(chatSendCommand);
  const backgroundSend = mobilePage.evaluate(text => window.TauriBridge.chat.sendMessage(text), '切页附件消费测试');
  const backgroundMaterializeRequest = await deferredBackgroundMaterialize.seen;
  deferredBackgroundMaterialize.respond({
    id: 'session-background-attachment-smoke',
    title: '新对话',
    created_at: new Date().toISOString(),
    updated_at: new Date().toISOString(),
    message_count: 0,
    transcript_revision: 'empty-background-attachment-revision',
  });
  const backgroundRequest = await deferredBackgroundSuccess.seen;
  await mobilePage.evaluate(() => window.TauriBridge.sessions.createNewSession());
  await mobilePage.waitForSelector('[data-testid="chat-greeting"]', { timeout: 5_000 });
  deferredBackgroundSuccess.respond({});
  await withSendBudget(backgroundSend.catch(() => {}), 'background send');
  await mobilePage.waitForFunction(() => (
    window.TauriBridge.state.get('chat').attachments.length === 0
  ), { timeout: 5_000 });
  const backgroundSuccessState = await mobilePage.evaluate(() => ({
    activeSessionId: window.TauriBridge.state.get('sessions').activeSessionId,
    attachments: window.TauriBridge.state.get('chat').attachments.length,
    greeting: !!document.querySelector('[data-testid="chat-greeting"]'),
  }));
  record('首轮发送期间切页不会把已消费附件遗留给新草稿',
    backgroundMaterializeRequest.command === createSessionCommand
      && backgroundRequest.args?.attachmentHandles?.includes(consumedHandle)
      && backgroundSuccessState.activeSessionId === null
      && backgroundSuccessState.attachments === 0
      && backgroundSuccessState.greeting,
    JSON.stringify(backgroundSuccessState));

  await mobilePage.evaluate(async () => {
    window.__webuiSmokeEvents = [];
    window.__webuiSmokeUnlisten = await window.__TAURI__.event.listen('chat:delta', event => {
      window.__webuiSmokeEvents.push(event);
    });
  });
  await desktop.waitFor(message => message.type === 'event_subscribe' && message.event === 'chat:delta');
  desktop.send({
    type: 'event',
    lease_id: desktop.leaseId,
    event: 'chat:delta',
    stream_epoch: streamEpoch,
    seq: 4,
    payload: { session_id: 'webui-smoke', text: 'stream-event-smoke' },
  });
  // Round-33 review MINOR 9: every wait in this file fails loudly at an
  // explicit budget — this one silently fell back to puppeteer's 30s default.
  await mobilePage.waitForFunction(() => window.__webuiSmokeEvents?.length === 1, { timeout: 10000 });
  const cursor = await mobilePage.evaluate(id => (
    JSON.parse(sessionStorage.getItem(`pinvou.web.cursor.${id}`) || '{}')
  ), endpointId);
  assert.deepEqual(cursor, { stream_epoch: streamEpoch, after_seq: 4 });

  const reconnectStart = desktop.messages.length;
  await mobilePage.reload({ waitUntil: 'networkidle0' });
  const resumed = await desktop.waitFor(message => (
    message.type === 'web_client_connected'
      && message.stream_epoch === streamEpoch
      && message.after_seq === 4
  ), reconnectStart, 15_000);
  await waitForSharedUi(mobilePage, 390, 844);
  record('事件序号写入游标并在页面重连时续传',
    resumed.stream_epoch === streamEpoch && resumed.after_seq === 4);

  const credentialLeak = relayHttpRequestTargets.find(target => (
    target.includes('#')
      || target.includes(endpointId)
      || target.includes(accessToken)
      || target.includes(desktopSecret)
  ));
  record('fragment endpoint/token 未进入 Relay 收到的 HTTP request-target',
    relayHttpRequestTargets.length > 0 && !credentialLeak,
    credentialLeak || `${relayHttpRequestTargets.length} requests inspected`);
  record('全程无浏览器运行时错误', pageErrors.length === 0, pageErrors.slice(0, 3).join(' | '));
  record('页面启动阶段确实调用了 allowlisted 桌面 RPC',
    desktop.rpcRequests.some(request => request.command === 'get_settings')
      && desktop.rpcRequests.some(request => request.command === 'web_access_list_sessions'));

  console.log(`\nALL ${results.length} FULL WEBUI JOURNEYS PASS`);
}

main().catch(error => {
  console.error('FATAL full WebUI smoke:', error.stack || error.message);
  console.error('WebUI smoke diagnostics:', JSON.stringify({
    browserWebSocketUrls,
    recentBrowserFrames: browserWebSocketFrames.slice(-20),
    pageErrors: pageErrors.slice(-10),
    desktopMessages: desktop?.messages?.slice(-20) || [],
  }, null, 2));
  process.exitCode = 1;
}).finally(async () => {
  try { desktop?.ws?.close(); } catch (_) {}
  try { await browser?.close(); } catch (_) {}
  try { relay?.kill('SIGTERM'); } catch (_) {}
  try { fs.rmSync(browserProfile, { recursive: true, force: true }); } catch (_) {}
  await sleep(25);
});
