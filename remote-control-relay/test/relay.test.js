import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { execFile, spawn } from "node:child_process";
import { chmod, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { request as httpRequest } from "node:http";
import crypto from "node:crypto";
import { createServer, connect } from "node:net";
import { connect as netConnect } from "node:net";
import { dirname, join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import WebSocket from "ws";

function getFreePort() {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.unref();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      server.close(() => {
        if (address && typeof address === "object") resolve(address.port);
        else reject(new Error("failed to allocate test port"));
      });
    });
  });
}

const relayDir = dirname(dirname(fileURLToPath(import.meta.url)));
const port = await getFreePort();
const httpUrl = `http://127.0.0.1:${port}`;
const wsUrl = `ws://127.0.0.1:${port}/pinvou3/remote/ws`;
let relay;
let testRoot;
let webDir;
let relayStatePath;

function waitForOutput(child, pattern, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => reject(new Error(`relay startup timeout: ${pattern}`)), timeoutMs);
    const onData = (chunk) => {
      stdout += String(chunk);
      if (!pattern.test(stdout)) return;
      clearTimeout(timer);
      child.stdout.off("data", onData);
      child.stderr.off("data", onErr);
      resolve(stdout);
    };
    const onErr = (chunk) => { stderr += String(chunk); };
    child.stdout.on("data", onData);
    child.stderr.on("data", onErr);
    child.once("exit", (code) => {
      clearTimeout(timer);
      child.stdout.off("data", onData);
      child.stderr.off("data", onErr);
      reject(new Error(`relay exited during startup: ${code}\nstdout:\n${stdout}\nstderr:\n${stderr}`));
    });
  });
}

// A container log line is written by the relay process and delivered to this
// process through a pipe: socket close and stderr arrival are independent
// events, so assertions on the line must wait for it instead of assuming it
// landed by the time the close handshake finished.
function waitForError(isolated, pattern, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    const started = Date.now();
    const poll = () => {
      if (pattern.test(isolated.errors())) return resolve();
      if (Date.now() - started > timeoutMs) {
        return reject(new Error(`timeout waiting for stderr ${pattern}\nstderr:\n${isolated.errors()}`));
      }
      setTimeout(poll, 25);
    };
    poll();
  });
}

function openSocket(url = wsUrl, options = {}) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url, options);
    ws.once("open", () => resolve(ws));
    ws.once("error", reject);
  });
}

function rejectedUpgrade(url, options = {}) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url, options);
    ws.once("open", () => {
      ws.close();
      reject(new Error("websocket upgrade unexpectedly succeeded"));
    });
    ws.once("unexpected-response", (_request, response) => {
      response.resume();
      resolve(response.statusCode);
    });
    ws.once("error", (error) => {
      if (/Unexpected server response/.test(error.message)) return;
      reject(error);
    });
  });
}

function nextMessage(ws, type, timeoutMs = 3000) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ws.off("message", onMessage);
      reject(new Error(`timeout waiting for ${type}`));
    }, timeoutMs);
    const onMessage = (data) => {
      const message = JSON.parse(String(data));
      if (message.type !== type) return;
      clearTimeout(timer);
      ws.off("message", onMessage);
      resolve(message);
    };
    ws.on("message", onMessage);
  });
}

// Like nextMessage, but resolves null instead of rejecting when no matching
// message arrives in time, so callers can branch on "the relay replied" vs
// "the relay stayed silent".
function nextMessageOrTimeout(ws, type, timeoutMs = 2500) {
  return nextMessage(ws, type, timeoutMs).catch((error) => {
    if (!String(error.message).startsWith("timeout waiting for")) throw error;
    return null;
  });
}

function expectNoMessage(ws, type, timeoutMs = 250) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ws.off("message", onMessage);
      resolve();
    }, timeoutMs);
    const onMessage = (data) => {
      const message = JSON.parse(String(data));
      if (message.type !== type) return;
      clearTimeout(timer);
      ws.off("message", onMessage);
      reject(new Error(`unexpected ${type}: ${String(data)}`));
    };
    ws.on("message", onMessage);
  });
}

function waitForClose(ws, timeoutMs = 3000) {
  if (ws.readyState === ws.CLOSED) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout waiting for websocket close")), timeoutMs);
    ws.once("close", () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

function waitForCloseInfo(ws, timeoutMs = 3000) {
  if (ws.readyState === ws.CLOSED) {
    return Promise.resolve({ code: null, reason: "" });
  }
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout waiting for websocket close")), timeoutMs);
    ws.once("close", (code, reason) => {
      clearTimeout(timer);
      resolve({ code, reason: reason.toString() });
    });
  });
}

// Inverse of waitForClose, like expectNoMessage is the inverse of nextMessage:
// resolves after timeoutMs with the socket never having closed, rejects as
// soon as it does.
function expectStillOpen(ws, timeoutMs = 250) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ws.off("close", onClose);
      resolve();
    }, timeoutMs);
    const onClose = () => {
      clearTimeout(timer);
      reject(new Error("websocket closed unexpectedly"));
    };
    ws.once("close", onClose);
  });
}

// Completes a websocket upgrade over a raw TCP socket and hands the raw
// socket back, for probes that must send hand-crafted frames the ws client
// would never emit. Deliberately sends no Origin header: the handshake then
// passes pre-auth, which is exactly the surface the receiver-error path
// guards. The key is generated per probe — a literal would be shaped like a
// credential and trip the secret scanner.
function upgradeRaw(port) {
  return new Promise((resolve, reject) => {
    const key = crypto.randomBytes(16).toString("base64");
    const sock = netConnect(port, "127.0.0.1");
    let buf = Buffer.alloc(0);
    const timer = setTimeout(() => {
      sock.destroy();
      reject(new Error("timeout waiting for the websocket upgrade"));
    }, 3000);
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      const headEnd = buf.indexOf("\r\n\r\n");
      if (headEnd === -1) return;
      const head = buf.subarray(0, headEnd).toString();
      clearTimeout(timer);
      sock.removeAllListeners("data");
      if (/^HTTP\/1\.1 101/.test(head)) {
        resolve(sock);
        return;
      }
      sock.destroy();
      reject(new Error(`upgrade rejected: ${head.split("\r\n")[0]}`));
    });
    sock.on("error", (error) => {
      clearTimeout(timer);
      reject(error);
    });
    sock.write(
      `GET /pinvou3/remote/ws HTTP/1.1\r\n`
      + `Host: 127.0.0.1:${port}\r\n`
      + `Upgrade: websocket\r\n`
      + `Connection: Upgrade\r\n`
      + `Sec-WebSocket-Key: ${key}\r\n`
      + `Sec-WebSocket-Version: 13\r\n\r\n`,
    );
  });
}

// Resolves when the raw socket closes; rejects if it stays open past the
// timeout, so an accept-and-stall regression fails loudly.
function waitForRawClose(sock, timeoutMs = 3000) {
  if (sock.destroyed) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout waiting for raw socket close")), timeoutMs);
    sock.once("close", () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

async function registerDesktop(endpointId, accessToken, desktopSecret, url = wsUrl, wsOptions = {}) {
  // wsOptions lets individual tests configure the desktop socket's maxPayload:
  // the three frame_too_large gate tests (two over-bound + one near-bound
  // positive control) use it to set the desktop inbound limit to the real
  // desktop bound, giving the "desktop undisturbed" assertion teeth — if a
  // rejected frame were still forwarded, the desktop-side 1009 close would go
  // red (with the default 100 MiB maxPayload the assertion is structurally
  // unobservable, Round-19 review; the near-bound leg was added in the
  // round-20 review and counted in the Round-21 review).
  const ws = await openSocket(url, wsOptions);
  const registered = nextMessage(ws, "desktop_endpoint_registered");
  ws.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: endpointId,
    access_token: accessToken,
    desktop_secret: desktopSecret,
  }));
  return { ws, registered: await registered };
}

async function joinWeb(endpointId, accessToken, options = {}, url = wsUrl) {
  const ws = await openSocket(url);
  const joined = nextMessage(ws, "web_client_joined");
  ws.send(JSON.stringify({
    v: 2,
    type: "web_client_join",
    endpoint_id: endpointId,
    access_token: accessToken,
    stream_epoch: options.streamEpoch || null,
    after_seq: options.afterSeq || 0,
  }));
  return { ws, joined: await joined };
}

function closeSocket(ws) {
  if (!ws) return;
  try { ws.close(); } catch {}
}

function waitForExit(child, timeoutMs = 3000) {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout waiting for relay exit")), timeoutMs);
    // Resolve on "close", not "exit": only "close" guarantees stdio (which the
    // assertions below inspect) has fully drained.
    child.once("close", () => {
      clearTimeout(timer);
      resolve();
    });
  });
}

async function stopRelay(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  await waitForExit(child);
}

// Sends one hand-built HTTP request and returns the raw response text; used
// where the WebSocket and fetch clients refuse to send malformed headers.
function rawRequest(hostPort, requestText) {
  return new Promise((resolve, reject) => {
    const socket = connect(hostPort, "127.0.0.1", () => {
      socket.end(requestText);
    });
    // A server that accepts but never answers must fail the test, not hang CI.
    socket.setTimeout(5000, () => socket.destroy());
    let text = "";
    socket.on("data", (chunk) => { text += String(chunk); });
    socket.once("error", reject);
    socket.once("close", () => resolve(text));
  });
}

// Builds one masked client-to-server frame with an empty payload: data
// frames carry text, control frames (pong) none. The ws client answers a
// server close frame automatically, so tests that must withhold the close
// handshake drive a raw socket with hand-built frames instead.
function maskedClientFrame(opcode, payload = Buffer.alloc(0)) {
  const mask = Buffer.from([0x2a, 0x5a, 0x1b, 0x6b]);
  const masked = Buffer.alloc(payload.length);
  for (let i = 0; i < payload.length; i++) masked[i] = payload[i] ^ mask[i % 4];
  const header = Buffer.alloc(payload.length < 126 ? 2 : 4);
  header[0] = 0x80 | opcode;
  if (payload.length < 126) {
    header[1] = 0x80 | payload.length;
  } else {
    header[1] = 0x80 | 126;
    header.writeUInt16BE(payload.length, 2);
  }
  return Buffer.concat([header, mask, masked]);
}

// Spawns a relay expected to die during startup and asserts that it exits
// nonzero leaving exactly one fixed [relay-error] line behind. The optional
// callback sees the child before it is stopped, for assertions beyond the
// shared three.
async function expectStartupFailure(env, expectedStderr, also = null) {
  const isolated = await spawnRelay(env, { awaitListening: false });
  try {
    await waitForExit(isolated.child, 10000);
    assert.notEqual(isolated.child.exitCode, 0);
    // A clean config rejection exits on its own; dying by signal (a hang
    // that stopRelay had to kill, or a crash path that signal-kills) must
    // fail this helper, not pass on the strength of the stderr line.
    assert.equal(isolated.child.signalCode, null, "startup failure died by signal");
    assert.equal(isolated.errors().trim(), expectedStderr);
    if (also) also(isolated);
  } finally {
    await stopRelay(isolated.child);
  }
}

// Captures stdout/stderr for assertions. Children expected NOT to come up
// (configuration failures) are spawned with awaitListening: false.
// The relay reads a fixed set of environment variables. Strip every one of
// them from the inherited environment — the whole PINVOU_REMOTE_* family by
// prefix, plus the unprefixed tuning knobs — so a variable exported in a CI
// runner cannot silently reconfigure spawned relays. Each spawn then sets
// exactly what it needs.
const RELAY_TUNING_ENV_NAMES = new Set([
  "ENDPOINT_CREATE_LIMIT", "ENDPOINT_CREATE_WINDOW_MS", "ENDPOINT_OFFLINE_TTL_MS",
  "HEARTBEAT_INTERVAL_MS", "MAX_ENDPOINTS", "MAX_PAYLOAD_BYTES",
  "MAX_RELAY_STATE_BYTES", "MAX_REVOKED_ENDPOINTS", "MAX_ROOMS",
  "MAX_WS_CONNECTIONS", "PORT", "ROOM_CREATE_LIMIT", "ROOM_CREATE_WINDOW_MS",
  "WS_AUTH_TIMEOUT_MS", "WS_CONNECT_LIMIT", "WS_CONNECT_WINDOW_MS",
  "WS_INGRESS_BYTE_LIMIT", "WS_INGRESS_MESSAGE_LIMIT", "WS_INGRESS_WINDOW_MS",
  "WS_MAX_BUFFERED_BYTES",
]);

function relayEnvironment() {
  const inherited = { ...process.env };
  for (const name of Object.keys(inherited)) {
    if (name.startsWith("PINVOU_REMOTE_") || RELAY_TUNING_ENV_NAMES.has(name)) {
      delete inherited[name];
    }
  }
  // Node itself reads these, not the relay: a runner-exported NODE_OPTIONS
  // could --require code into every spawned child, and NODE_PATH could
  // reroute module resolution.
  delete inherited.NODE_OPTIONS;
  delete inherited.NODE_PATH;
  return inherited;
}

test("spawned relay environments strip node injection vectors", () => {
  const savedOptions = process.env.NODE_OPTIONS;
  const savedPath = process.env.NODE_PATH;
  process.env.NODE_OPTIONS = "--require=/tmp/pinvou-injected.cjs";
  process.env.NODE_PATH = "/tmp/pinvou-injected-modules";
  try {
    const env = relayEnvironment();
    assert.ok(!("NODE_OPTIONS" in env), "NODE_OPTIONS reached the spawned relay");
    assert.ok(!("NODE_PATH" in env), "NODE_PATH reached the spawned relay");
    assert.ok(!("PINVOU_REMOTE_STATE_PATH" in env), "prefix stripping regressed");
    assert.ok(!("PORT" in env), "knob stripping regressed");
  } finally {
    if (savedOptions === undefined) delete process.env.NODE_OPTIONS;
    else process.env.NODE_OPTIONS = savedOptions;
    if (savedPath === undefined) delete process.env.NODE_PATH;
    else process.env.NODE_PATH = savedPath;
  }
});

test("the strip list covers every variable server.js reads", async () => {
  // Stripping only protects spawned relays while RELAY_TUNING_ENV_NAMES
  // tracks what server.js actually reads: a knob added to the server but not
  // to this list would leave spawned relays ambient-configurable with
  // nothing failing. Read the source and pin the coupling.
  const source = await readFile(join(relayDir, "server.js"), "utf8");
  const read = new Set();
  for (const match of source.matchAll(/process\.env\.([A-Za-z0-9_]+)/gu)) {
    read.add(match[1]);
  }
  // A refactor to computed env access would shrink the scan to a vacuous
  // pass; the read count is pinned so that cannot happen silently.
  assert.ok(read.size >= 20, `env read scan found too few names: ${[...read].sort().join(",")}`);
  for (const name of read) {
    assert.ok(
      name.startsWith("PINVOU_REMOTE_") || RELAY_TUNING_ENV_NAMES.has(name),
      `${name} is read by server.js but not stripped from spawned environments`,
    );
  }
});

async function spawnRelay(env = {}, { awaitListening = true } = {}) {
  const isolatedPort = await getFreePort();
  const statePath = env.PINVOU_REMOTE_STATE_PATH
    || join(testRoot, `relay-state-${isolatedPort}-${Date.now()}-${Math.random().toString(16).slice(2)}.json`);
  const child = spawn(process.execPath, [join(relayDir, "server.js")], {
    cwd: relayDir,
    env: {
      ...relayEnvironment(),
      PORT: String(isolatedPort),
      // Loopback unless a test opts out: the server default would bind every
      // interface and expose the test relay to the LAN for the suite's run.
      PINVOU_REMOTE_HOST: "127.0.0.1",
      PINVOU_REMOTE_PUBLIC_BASE_PATH: "/pinvou3/remote",
      PINVOU_REMOTE_WEB_DIR: webDir,
      HEARTBEAT_INTERVAL_MS: "5000",
      PINVOU_REMOTE_STATE_PATH: statePath,
      ...env,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let output = "";
  let errors = "";
  child.stdout.on("data", (chunk) => { output += String(chunk); });
  child.stderr.on("data", (chunk) => { errors += String(chunk); });
  if (awaitListening) {
    // Kill before propagating: a failed wait must not orphan the child.
    try { await waitForOutput(child, /pinvou remote relay listening/); }
    catch (error) { child.kill(); throw error; }
  }
  return {
    child,
    port: isolatedPort,
    httpUrl: `http://127.0.0.1:${isolatedPort}`,
    wsUrl: `ws://127.0.0.1:${isolatedPort}/pinvou3/remote/ws`,
    statePath,
    output: () => output,
    errors: () => errors,
  };
}

before(async () => {
  testRoot = await mkdtemp(join(tmpdir(), "pinvou-relay-v2-test-"));
  webDir = join(testRoot, "web-dist");
  relayStatePath = join(testRoot, "relay-state.json");
  await mkdir(webDir, { recursive: true });
  await mkdir(join(webDir, "assets"), { recursive: true });
  await writeFile(join(webDir, "index.html"), "<!doctype html><title>PINVOU WebUI v2</title><main id=app></main>");
  await writeFile(join(webDir, "app.js"), "window.__pinvou_webui_v2__ = true;\n");
  await writeFile(join(webDir, "assets", "app-01234567.js"), "window.__hashed__ = true;\n");
  await writeFile(join(webDir, "assets", "brand-banner.jpg"), "fixed-name-asset\n");
  relay = spawn(process.execPath, [join(relayDir, "server.js")], {
    cwd: relayDir,
    env: {
      ...relayEnvironment(),
      PORT: String(port),
      PINVOU_REMOTE_HOST: "127.0.0.1",
      PINVOU_REMOTE_PUBLIC_BASE_PATH: "/pinvou3/remote",
      PINVOU_REMOTE_WEB_DIR: webDir,
      PINVOU_REMOTE_STATE_PATH: relayStatePath,
      HEARTBEAT_INTERVAL_MS: "5000",
      PINVOU_REMOTE_TRUSTED_PROXY_IPS: "127.0.0.1",
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  try { await waitForOutput(relay, /pinvou remote relay listening/); }
  catch (error) { relay.kill(); throw error; }
});

after(async () => {
  await stopRelay(relay);
  await rm(testRoot, { recursive: true, force: true });
});

test("serves the built WebUI SPA at the public base path", async () => {
  const root = await fetch(`${httpUrl}/pinvou3/remote/`);
  assert.equal(root.status, 200);
  assert.match(await root.text(), /PINVOU WebUI v2/);
  assert.equal(root.headers.get("cache-control"), "no-store");
  assert.match(root.headers.get("content-security-policy"), /connect-src 'self' ws: wss:/);
  assert.equal(root.headers.get("referrer-policy"), "no-referrer");

  const spa = await fetch(`${httpUrl}/pinvou3/remote/conversations/current`);
  assert.equal(spa.status, 200);
  assert.match(await spa.text(), /PINVOU WebUI v2/);

  const asset = await fetch(`${httpUrl}/pinvou3/remote/app.js`);
  assert.equal(asset.status, 200);
  assert.match(asset.headers.get("content-type"), /text\/javascript/);
  assert.equal(asset.headers.get("cache-control"), "no-cache");

  const hashedAsset = await fetch(`${httpUrl}/pinvou3/remote/assets/app-01234567.js`);
  assert.equal(hashedAsset.status, 200);
  assert.match(hashedAsset.headers.get("cache-control"), /immutable/);

  const fixedAsset = await fetch(`${httpUrl}/pinvou3/remote/assets/brand-banner.jpg`);
  assert.equal(fixedAsset.status, 200);
  assert.equal(fixedAsset.headers.get("cache-control"), "no-cache");

  const missingAsset = await fetch(`${httpUrl}/pinvou3/remote/missing.css`);
  assert.equal(missingAsset.status, 404);
  const outside = await fetch(`${httpUrl}/not-the-webui`);
  assert.equal(outside.status, 404);
});

// Swap-out between stat and read (a deploy replacing web/dist): a readFile
// failure must be answered with 503, not become an unhandled rejection in the
// async handler that kills the whole relay (the same poisoned-input discipline
// as the Host header guard). The read failure is triggered deterministically
// with an unreadable index.html (root and Windows ignore that permission bit;
// skipped when the scenario cannot hold).
const unreadableFileScenario =
  process.platform !== "win32" && typeof process.getuid === "function" && process.getuid() !== 0;
test("answers 503 when the web dist file fails between stat and read", { skip: !unreadableFileScenario }, async () => {
  const isolatedWeb = await mkdtemp(join(tmpdir(), "pinvou-relay-webout-"));
  await writeFile(join(isolatedWeb, "index.html"), "<!doctype html><title>temp</title>");
  const isolated = await spawnRelay({ PINVOU_REMOTE_WEB_DIR: isolatedWeb });
  try {
    await chmod(join(isolatedWeb, "index.html"), 0o000);
    const unreadable = await fetch(`${isolated.httpUrl}/pinvou3/remote/`);
    assert.equal(unreadable.status, 503);
    assert.equal(unreadable.headers.get("cache-control"), "no-store");
    assert.equal(isolated.child.exitCode, null, "the relay must survive the read failure");

    await chmod(join(isolatedWeb, "index.html"), 0o644);
    const restored = await fetch(`${isolated.httpUrl}/pinvou3/remote/`);
    assert.equal(restored.status, 200);
    assert.equal(isolated.child.exitCode, null);
  } finally {
    await chmod(join(isolatedWeb, "index.html"), 0o644);
    await stopRelay(isolated.child);
    await rm(isolatedWeb, { recursive: true, force: true });
  }
});

test("healthz exposes aggregate endpoint counters and no identifiers", async () => {
  const response = await fetch(`${httpUrl}/pinvou3/remote/healthz`);
  assert.equal(response.status, 200);
  const health = await response.json();
  assert.deepEqual(Object.keys(health).sort(), [
    "connected_endpoint_count",
    "desktop_offline_count",
    "desktop_open_count",
    "endpoint_count",
    "ok",
    "receiver_error_terminations",
    "room_count",
    "unauthenticated_connection_count",
    "web_client_open_count",
    "ws_connection_count",
  ]);
  assert.equal(JSON.stringify(health).includes("token"), false);
});

test("registers a persistent endpoint and blind-forwards only v2 message types", async (t) => {
  const endpointId = `endpoint_forward_${Date.now()}`;
  const accessToken = "access-token-forward-0000000000000001";
  const desktopSecret = "desktop-secret-forward-0000000000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const webConnected = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken, { streamEpoch: "epoch-a", afterSeq: 41 });
  t.after(() => { closeSocket(web.ws); closeSocket(desktop.ws); });

  assert.equal(desktop.registered.endpoint_id, endpointId);
  assert.equal(desktop.registered.web_client_connected, false);
  assert.equal(web.joined.desktop_connected, true);
  assert.match(web.joined.lease_id, /^lease_/);
  assert.deepEqual(await webConnected, {
    v: 2,
    type: "web_client_connected",
    web_rejoining: false,
    endpoint_id: endpointId,
    lease_id: web.joined.lease_id,
    stream_epoch: "epoch-a",
    after_seq: 41,
  });

  const forwardedRpc = nextMessage(desktop.ws, "rpc_request");
  web.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    lease_id: "attacker-controlled",
    id: "rpc-1",
    client_request_id: "rpc-1",
    command: "list_sessions",
    args: { offset: 3 },
    desktop_secret: "must-not-cross-relay",
  }));
  assert.deepEqual(await forwardedRpc, {
    v: 2,
    type: "rpc_request",
    endpoint_id: endpointId,
    lease_id: web.joined.lease_id,
    id: "rpc-1",
    client_request_id: "rpc-1",
    command: "list_sessions",
    args: { offset: 3 },
  });

  const response = nextMessage(web.ws, "rpc_response");
  desktop.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_response",
    id: "rpc-1",
    ok: true,
    result: ["session-a"],
    access_token: "must-not-cross-relay",
  }));
  assert.deepEqual(await response, {
    v: 2,
    type: "rpc_response",
    endpoint_id: endpointId,
    lease_id: web.joined.lease_id,
    id: "rpc-1",
    ok: true,
    result: ["session-a"],
  });

  for (const type of ["event_subscribe", "event_unsubscribe", "client_ready"]) {
    const forwarded = nextMessage(desktop.ws, type);
    web.ws.send(JSON.stringify({ v: 2, type, event: "engine:event", after_seq: 4 }));
    assert.equal((await forwarded).lease_id, web.joined.lease_id);
  }
  for (const type of ["event", "stream_reset", "desktop_snapshot"]) {
    const forwarded = nextMessage(web.ws, type);
    desktop.ws.send(JSON.stringify({ v: 2, type, payload: { marker: type } }));
    const message = await forwarded;
    assert.equal(message.lease_id, web.joined.lease_id);
    assert.deepEqual(message.payload, { marker: type });
  }

  const unsupported = nextMessage(web.ws, "error");
  web.ws.send(JSON.stringify({ v: 2, type: "desktop_endpoint_revoke", endpoint_id: endpointId }));
  assert.equal((await unsupported).code, "invalid_desktop_secret");
});

test("a newer Web client takes over the endpoint lease", async (t) => {
  const endpointId = `endpoint_takeover_${Date.now()}`;
  const accessToken = "access-token-takeover-000000000000001";
  const desktopSecret = "desktop-secret-takeover-0000000000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const firstConnected = nextMessage(desktop.ws, "web_client_connected");
  const first = await joinWeb(endpointId, accessToken);
  await firstConnected;
  const replaced = nextMessage(first.ws, "endpoint_replaced");
  const secondConnected = nextMessage(desktop.ws, "web_client_connected");
  const second = await joinWeb(endpointId, accessToken, { afterSeq: 9 });
  t.after(() => { closeSocket(first.ws); closeSocket(second.ws); closeSocket(desktop.ws); });

  assert.equal((await replaced).lease_id, first.joined.lease_id);
  await waitForClose(first.ws);
  assert.notEqual(second.joined.lease_id, first.joined.lease_id);
  assert.equal((await secondConnected).lease_id, second.joined.lease_id);

  desktop.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_response",
    lease_id: first.joined.lease_id,
    id: "stale-rpc",
    ok: true,
  }));
  await expectNoMessage(second.ws, "rpc_response");

  const current = nextMessage(second.ws, "rpc_response");
  desktop.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_response",
    lease_id: second.joined.lease_id,
    id: "current-rpc",
    ok: true,
  }));
  assert.equal((await current).id, "current-rpc");
});

test("desktop can reconnect to the same endpoint within the offline TTL", async (t) => {
  const endpointId = `endpoint_reconnect_${Date.now()}`;
  const accessToken = "access-token-reconnect-00000000000001";
  const desktopSecret = "desktop-secret-reconnect-000000000001";
  const firstDesktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const initialConnected = nextMessage(firstDesktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken, { streamEpoch: "epoch-r", afterSeq: 77 });
  await initialConnected;
  t.after(() => { closeSocket(web.ws); closeSocket(firstDesktop.ws); });

  const offline = nextMessage(web.ws, "desktop_connection_state");
  firstDesktop.ws.terminate();
  assert.equal((await offline).status, "offline");
  const offlineHealth = await (await fetch(`${httpUrl}/pinvou3/remote/healthz`)).json();
  assert.ok(offlineHealth.desktop_offline_count >= 1);

  const secondDesktopSocket = await openSocket();
  const registered = nextMessage(secondDesktopSocket, "desktop_endpoint_registered");
  const online = nextMessage(web.ws, "desktop_connection_state");
  const connected = nextMessage(secondDesktopSocket, "web_client_connected");
  secondDesktopSocket.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: endpointId,
    access_token: accessToken,
    desktop_secret: desktopSecret,
  }));
  t.after(() => closeSocket(secondDesktopSocket));
  assert.equal((await registered).web_client_connected, true);
  assert.equal((await online).status, "connected");
  assert.deepEqual(await connected, {
    v: 2,
    type: "web_client_connected",
    web_rejoining: false,
    endpoint_id: endpointId,
    lease_id: web.joined.lease_id,
    stream_epoch: "epoch-r",
    after_seq: 77,
  });
});

test("invalid credentials cannot join or replace a desktop", async (t) => {
  const endpointId = `endpoint_auth_${Date.now()}`;
  const accessToken = "access-token-auth-000000000000000001";
  const desktopSecret = "desktop-secret-auth-000000000000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  t.after(() => closeSocket(desktop.ws));

  const badWeb = await openSocket();
  const badWebError = nextMessage(badWeb, "error");
  badWeb.send(JSON.stringify({
    v: 2,
    type: "web_client_join",
    endpoint_id: endpointId,
    access_token: "wrong-token",
  }));
  assert.equal((await badWebError).code, "invalid_token");
  await waitForClose(badWeb);

  const badDesktop = await openSocket();
  const badDesktopError = nextMessage(badDesktop, "error");
  badDesktop.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: endpointId,
    access_token: accessToken,
    desktop_secret: "wrong-secret",
  }));
  assert.equal((await badDesktopError).code, "invalid_desktop_secret");
  await waitForClose(badDesktop);
  assert.equal(desktop.ws.readyState, desktop.ws.OPEN);
});

test("requires exact v2 messages and rejects legacy token aliases before authentication", async (t) => {
  const sockets = [];
  t.after(() => sockets.forEach(closeSocket));

  const missingVersion = await openSocket();
  sockets.push(missingVersion);
  const versionError = nextMessage(missingVersion, "error");
  missingVersion.send(JSON.stringify({
    type: "web_client_join",
    endpoint_id: "endpoint_missing_version",
    access_token: "access-token-missing-version-00000001",
  }));
  assert.equal((await versionError).code, "unsupported_protocol_version");
  await waitForClose(missingVersion);

  for (const alias of ["token", "pairing_token"]) {
    const socket = await openSocket();
    sockets.push(socket);
    const aliasError = nextMessage(socket, "error");
    socket.send(JSON.stringify({
      v: 2,
      type: "web_client_join",
      endpoint_id: `endpoint_legacy_${alias}`,
      [alias]: "legacy-token-must-not-authenticate",
    }));
    assert.equal((await aliasError).code, "legacy_token_alias_unsupported");
    await waitForClose(socket);
  }

  const mixedCredentials = await openSocket();
  sockets.push(mixedCredentials);
  const mixedError = nextMessage(mixedCredentials, "error");
  mixedCredentials.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: "endpoint_mixed_credentials",
    access_token: "access-token-current-0000000000000001",
    token: "legacy-token-must-not-be-tolerated",
    desktop_secret: "desktop-secret-current-0000000000001",
  }));
  assert.equal((await mixedError).code, "legacy_token_alias_unsupported");
  await waitForClose(mixedCredentials);
});

test("rejects non-v2 rpc, event, client_ready, and revoke after authentication", async (t) => {
  const endpointId = `endpoint_version_${Date.now()}`;
  const accessToken = "access-token-version-0000000000000001";
  const desktopSecret = "desktop-secret-version-0000000000001";
  const sockets = [];
  t.after(() => sockets.forEach(closeSocket));

  let desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  sockets.push(desktop.ws);
  let connected = nextMessage(desktop.ws, "web_client_connected");
  let web = await joinWeb(endpointId, accessToken);
  sockets.push(web.ws);
  await connected;

  let notForwarded = expectNoMessage(desktop.ws, "rpc_request");
  let versionError = nextMessage(web.ws, "error");
  web.ws.send(JSON.stringify({
    type: "rpc_request",
    id: "rpc-without-version",
    command: "list_sessions",
    args: {},
  }));
  assert.equal((await versionError).code, "unsupported_protocol_version");
  await notForwarded;
  await waitForClose(web.ws);

  connected = nextMessage(desktop.ws, "web_client_connected");
  web = await joinWeb(endpointId, accessToken);
  sockets.push(web.ws);
  await connected;
  notForwarded = expectNoMessage(desktop.ws, "client_ready");
  versionError = nextMessage(web.ws, "error");
  web.ws.send(JSON.stringify({ v: 1, type: "client_ready" }));
  assert.equal((await versionError).code, "unsupported_protocol_version");
  await notForwarded;
  await waitForClose(web.ws);

  connected = nextMessage(desktop.ws, "web_client_connected");
  web = await joinWeb(endpointId, accessToken);
  sockets.push(web.ws);
  await connected;
  notForwarded = expectNoMessage(web.ws, "event");
  versionError = nextMessage(desktop.ws, "error");
  desktop.ws.send(JSON.stringify({
    v: "2",
    type: "event",
    payload: { must_not_cross: true },
  }));
  assert.equal((await versionError).code, "unsupported_protocol_version");
  await notForwarded;
  await waitForClose(desktop.ws);

  desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  sockets.push(desktop.ws);
  versionError = nextMessage(desktop.ws, "error");
  desktop.ws.send(JSON.stringify({
    type: "desktop_endpoint_revoke",
    endpoint_id: endpointId,
    desktop_secret: desktopSecret,
  }));
  assert.equal((await versionError).code, "unsupported_protocol_version");
  await waitForClose(desktop.ws);

  const survivingEndpoint = await joinWeb(endpointId, accessToken);
  sockets.push(survivingEndpoint.ws);
  assert.equal(survivingEndpoint.joined.endpoint_id, endpointId);
});

test("a cross-endpoint revoker keeps its own session", async () => {
  const isolated = await spawnRelay({ WS_CONNECT_LIMIT: "20" });
  let desktopA;
  let desktopB;
  try {
    desktopA = await registerDesktop(
      "endpoint_revoke_self_a",
      "revoke-self-token-a-0000000000001",
      "revoke-self-secret-a-000000000001",
      isolated.wsUrl,
    );
    await desktopA.registered;
    desktopB = await registerDesktop(
      "endpoint_revoke_self_b",
      "revoke-self-token-b-0000000000001",
      "revoke-self-secret-b-000000000001",
      isolated.wsUrl,
    );
    await desktopB.registered;
    // A's desktop revokes endpoint B with B's secret.
    desktopA.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: "endpoint_revoke_self_b",
      desktop_secret: "revoke-self-secret-b-000000000001",
    }));
    await nextMessage(desktopA.ws, "desktop_endpoint_revoked");
    // A's own endpoint must survive with its desktop still connected.
    await new Promise((resolve) => setTimeout(resolve, 300));
    const health = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
    assert.equal(health.endpoint_count, 1);
    assert.equal(health.desktop_offline_count, 0);
    // The surviving session must still work: B is gone, so an rpc_request
    // from A's desktop-role socket is refused as unsupported_message_type
    // (desktops may not originate rpc_request) — an answered error proving
    // the socket is alive, not a dead one.
    desktopA.ws.send(JSON.stringify({
      v: 2,
      type: "rpc_request",
      request_id: "post-revoke-1",
      payload: { tool: "ping" },
    }));
    await nextMessage(desktopA.ws, "error");
  } finally {
    closeSocket(desktopA.ws);
    closeSocket(desktopB.ws);
    await stopRelay(isolated.child);
  }
});

test("an unauthenticated cross-endpoint revoker stays bounded by the auth timeout", async () => {
  // The secret authorizes the revoke itself, but a revoker that never
  // authenticated keeps its socket after a cross-endpoint revoke — so the
  // authentication timer, cleared when the revoke started, must be re-armed.
  // Without that, the socket holds a connection (and a healthz
  // unauthenticated counter) forever.
  const isolated = await spawnRelay({ WS_AUTH_TIMEOUT_MS: "1500", WS_CONNECT_LIMIT: "20" });
  let desktopB;
  let revoker;
  try {
    desktopB = await registerDesktop(
      "endpoint_revoke_unk_b",
      "revoke-unk-token-b-0000000000001",
      "revoke-unk-secret-b-0000000000001",
      isolated.wsUrl,
    );
    await desktopB.registered;
    revoker = await openSocket(isolated.wsUrl);
    const revoked = nextMessage(revoker, "desktop_endpoint_revoked");
    revoker.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: "endpoint_revoke_unk_b",
      desktop_secret: "revoke-unk-secret-b-0000000000001",
    }));
    await revoked;
    // The endpoint is gone; the revoker has no credentials left to
    // authenticate with and must be closed by the re-armed timeout.
    await waitForClose(revoker, 6000);
  } finally {
    closeSocket(revoker);
    closeSocket(desktopB?.ws);
    await stopRelay(isolated.child);
  }
});

test("desktop revoke invalidates the persistent link", async (t) => {
  const endpointId = `endpoint_revoke_${Date.now()}`;
  const accessToken = "access-token-revoke-00000000000001";
  const desktopSecret = "desktop-secret-revoke-000000000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;
  t.after(() => { closeSocket(web.ws); closeSocket(desktop.ws); });

  const revokedAck = nextMessage(desktop.ws, "desktop_endpoint_revoked");
  const revokedWeb = nextMessage(web.ws, "endpoint_revoked");
  desktop.ws.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_revoke",
    endpoint_id: endpointId,
    desktop_secret: desktopSecret,
    reason: "refreshed",
  }));
  assert.equal((await revokedAck).endpoint_id, endpointId);
  assert.equal((await revokedWeb).reason, "refreshed");

  const persistedState = JSON.parse(await readFile(relayStatePath, "utf8"));
  assert.equal(persistedState.version, 1);
  assert.ok(persistedState.revoked_endpoints.some((entry) => entry.endpoint_id === endpointId));

  const stale = await openSocket();
  const error = nextMessage(stale, "error");
  stale.send(JSON.stringify({
    v: 2,
    type: "web_client_join",
    endpoint_id: endpointId,
    access_token: accessToken,
  }));
  assert.equal((await error).code, "endpoint_not_found");
  closeSocket(stale);

  const staleDesktop = await openSocket();
  const staleDesktopError = nextMessage(staleDesktop, "error");
  staleDesktop.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: endpointId,
    access_token: accessToken,
    desktop_secret: desktopSecret,
  }));
  assert.equal((await staleDesktopError).code, "endpoint_revoked");
  await waitForClose(staleDesktop);
});

test("replaces a live desktop and retires its socket with 4001", async (t) => {
  const endpointId = `endpoint_replace_${Date.now()}`;
  const accessToken = "access-token-replace-000000000000001";
  const desktopSecret = "desktop-secret-replace-0000000000001";
  const first = await registerDesktop(endpointId, accessToken, desktopSecret);
  // Attach both listeners before the second registration: the notification
  // and the close land while it is being processed.
  const retired = new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("retired desktop was not closed")), 3000);
    first.ws.once("close", (code) => { clearTimeout(timer); resolve(code); });
  });
  const replaced = nextMessage(first.ws, "desktop_endpoint_replaced");
  const second = await registerDesktop(endpointId, accessToken, desktopSecret);
  t.after(() => { closeSocket(first.ws); closeSocket(second.ws); });
  // The live predecessor is notified and closed with the replacement code,
  // and ownership moves: a forwarded Web request reaches the replacement,
  // never the retired socket.
  assert.equal((await replaced).endpoint_id, endpointId);
  assert.equal(await retired, 4001);
  const web = await joinWeb(endpointId, accessToken);
  const forwarded = nextMessage(second.ws, "rpc_request");
  web.ws.send(JSON.stringify({ v: 2, type: "rpc_request", payload: { n: 1 } }));
  assert.equal((await forwarded).endpoint_id, endpointId);
  await expectNoMessage(first.ws, "rpc_request");
  closeSocket(web.ws);
});

test("revoke tombstone survives Relay restart and permits a fresh endpoint id", async () => {
  const statePath = join(testRoot, `restart-revoke-${Date.now()}.json`);
  const endpointId = `endpoint_restart_revoke_${Date.now()}`;
  const accessToken = "access-token-restart-revoke-0000000001";
  const desktopSecret = "desktop-secret-restart-revoke-000000001";
  let isolated = await spawnRelay({ PINVOU_REMOTE_STATE_PATH: statePath });
  try {
    const desktop = await registerDesktop(
      endpointId,
      accessToken,
      desktopSecret,
      isolated.wsUrl,
    );
    const revoked = nextMessage(desktop.ws, "desktop_endpoint_revoked");
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: endpointId,
      desktop_secret: desktopSecret,
      reason: "restart-test",
    }));
    await revoked;
    await waitForClose(desktop.ws);
    await stopRelay(isolated.child);

    isolated = await spawnRelay({ PINVOU_REMOTE_STATE_PATH: statePath });
    const stale = await openSocket(isolated.wsUrl);
    const staleError = nextMessage(stale, "error");
    stale.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_register",
      endpoint_id: endpointId,
      access_token: accessToken,
      desktop_secret: desktopSecret,
    }));
    assert.equal((await staleError).code, "endpoint_revoked");
    await waitForClose(stale);

    const fresh = await registerDesktop(
      `${endpointId}_fresh`,
      "access-token-restart-fresh-00000000001",
      "desktop-secret-restart-fresh-000000001",
      isolated.wsUrl,
    );
    assert.match(fresh.registered.endpoint_id, /_fresh$/);
    const freshRevoked = nextMessage(fresh.ws, "desktop_endpoint_revoked");
    fresh.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: `${endpointId}_fresh`,
      desktop_secret: "desktop-secret-restart-fresh-000000001",
    }));
    await freshRevoked;
    const updatedState = JSON.parse(await readFile(statePath, "utf8"));
    assert.deepEqual(
      updatedState.revoked_endpoints.map((entry) => entry.endpoint_id).sort(),
      [endpointId, `${endpointId}_fresh`].sort(),
    );
  } finally {
    await stopRelay(isolated.child);
  }
});

test("revoke fails closed without ACK when the tombstone cannot be persisted", async () => {
  const blockedParent = join(testRoot, `blocked-state-parent-${Date.now()}`);
  const statePath = join(blockedParent, "relay-state.json");
  const isolated = await spawnRelay({ PINVOU_REMOTE_STATE_PATH: statePath });
  const endpointId = `endpoint_revoke_failure_${Date.now()}`;
  const accessToken = "access-token-revoke-failure-000000001";
  const desktopSecret = "desktop-secret-revoke-failure-00000001";
  try {
    const desktop = await registerDesktop(
      endpointId,
      accessToken,
      desktopSecret,
      isolated.wsUrl,
    );
    await writeFile(blockedParent, "not-a-directory");
    const persistenceError = nextMessage(desktop.ws, "error");
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: endpointId,
      desktop_secret: desktopSecret,
    }));
    assert.equal((await persistenceError).code, "revoke_persistence_failed");
    await waitForClose(desktop.ws);

    // Persistence failures log the fixed event code and the errno name only:
    // never the endpoint id (a persistent device identifier) nor raw fs error
    // text (which embeds paths). This is the relay's only stderr output.
    assert.equal(isolated.errors().trim(), "[relay-error] revocation_persist_failed code=EEXIST");

    await rm(blockedParent, { force: true });
    const reconnect = await registerDesktop(
      endpointId,
      accessToken,
      desktopSecret,
      isolated.wsUrl,
    );
    assert.equal(reconnect.registered.endpoint_id, endpointId);
    closeSocket(reconnect.ws);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("forwards payloads larger than the previous 1 MiB limit", async (t) => {
  const endpointId = `endpoint_payload_${Date.now()}`;
  const accessToken = "access-token-payload-0000000000001";
  const desktopSecret = "desktop-secret-payload-00000000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;
  t.after(() => { closeSocket(web.ws); closeSocket(desktop.ws); });
  const snapshot = nextMessage(web.ws, "desktop_snapshot", 5000);
  desktop.ws.send(JSON.stringify({
    v: 2,
    type: "desktop_snapshot",
    payload: { text: "x".repeat(1_200_000) },
  }));
  assert.equal((await snapshot).payload.text.length, 1_200_000);
});

test("terminates a stalled web client at the outbound high-water mark", async (t) => {
  // send() must track the accumulated outbound backlog: a recipient that
  // stops reading lets frames queue in the socket and ws sender, and once
  // bufferedAmount plus the next frame crosses WS_MAX_BUFFERED_BYTES that
  // destination is terminated instead of the relay queueing without bound.
  const endpointId = `endpoint_high_water_${Date.now()}`;
  const accessToken = "access-token-high-water-00000000001";
  const desktopSecret = "desktop-secret-high-water-000000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;
  t.after(() => { closeSocket(web.ws); closeSocket(desktop.ws); });
  // Stop the web client from reading so the relay's writes back up; paused
  // sockets still learn about an abrupt server-side termination through the
  // socket's own close/error events.
  web.ws._socket.pause();
  const terminated = new Promise((resolve, reject) => {
    const timer = setTimeout(
      () => reject(new Error("stalled web client was not terminated at the high-water mark")),
      15000,
    );
    const done = () => { clearTimeout(timer); resolve(); };
    web.ws.once("close", done);
    web.ws.once("error", done);
  });
  const frame = JSON.stringify({ v: 2, type: "event", payload: { text: "x".repeat(512 * 1024) } });
  for (let i = 0; i < 40; i += 1) desktop.ws.send(frame);
  // A paused socket cannot observe the abrupt termination while frames sit
  // queued ahead of it (the reset lands behind the unread data), so resume
  // reading before waiting for the close.
  await new Promise((resolve) => setTimeout(resolve, 500));
  web.ws._socket.resume();
  await terminated;
  // The relay is unharmed and the desktop link is unaffected.
  const health = await (await fetch(`${httpUrl}/pinvou3/remote/healthz`)).json();
  assert.ok(health.ok);
  assert.equal(desktop.ws.readyState, desktop.ws.OPEN);
});

test("closes a websocket that does not authenticate in time", async () => {
  const isolated = await spawnRelay({ WS_AUTH_TIMEOUT_MS: "1000" });
  try {
    const ws = await openSocket(isolated.wsUrl);
    const error = nextMessage(ws, "error", 2500);
    assert.equal((await error).code, "authentication_timeout");
    await waitForClose(ws);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("a policy close terminates a peer that withholds the close handshake", async () => {
  // ws.close() waits for the peer's half of the close handshake; a hostile
  // peer that never answers would otherwise keep the socket open — receiving
  // frames outside ingress accounting — until ws's own 30 s close timeout.
  // The drain deadline must destroy such a socket far sooner, after the
  // queued error message has been delivered.
  const isolated = await spawnRelay({ WS_AUTH_TIMEOUT_MS: "800" });
  const socket = connect(isolated.port, "127.0.0.1");
  try {
    await new Promise((resolve, reject) => {
      socket.once("error", reject);
      socket.once("connect", resolve);
    });
    const key = Buffer.alloc(16, 7).toString("base64");
    socket.write(
      "GET /pinvou3/remote/ws HTTP/1.1\r\n"
      + `Host: 127.0.0.1:${isolated.port}\r\n`
      + "Upgrade: websocket\r\n"
      + "Connection: Upgrade\r\n"
      + `Sec-WebSocket-Key: ${key}\r\n`
      + "Sec-WebSocket-Version: 13\r\n\r\n",
    );
    let received = Buffer.alloc(0);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("no 101 upgrade")), 5000);
      const onData = (chunk) => {
        received = Buffer.concat([received, chunk]);
        if (!received.includes("\r\n\r\n")) return;
        clearTimeout(timer);
        socket.off("data", onData);
        socket.on("data", (more) => { received = Buffer.concat([received, more]); });
        assert.match(received.toString("latin1"), /^HTTP\/1\.1 101/u);
        resolve();
      };
      socket.on("data", onData);
    });
    // Never authenticate: the server closes gracefully with
    // authentication_timeout at ~800 ms. Keep the socket busy instead of
    // answering the close handshake: data frames to feed the drain, plus
    // unsolicited pongs so the heartbeat cannot reap what the drain is
    // supposed to bound.
    const keepBusy = setInterval(() => {
      if (socket.destroyed) return;
      socket.write(maskedClientFrame(0x1, Buffer.from("x")));
      socket.write(maskedClientFrame(0xa));
    }, 200);
    try {
      const started = Date.now();
      await Promise.race([
        new Promise((resolve) => socket.once("close", resolve)),
        new Promise((_, reject) => setTimeout(
          () => reject(new Error("draining socket outlived the close deadline")),
          12000,
        )),
      ]);
      const elapsed = Date.now() - started;
      // Far below ws's own 30 s close timeout, above the 800 ms auth timeout
      // plus the 5 s drain with margin for slow CI.
      assert.ok(elapsed < 12000, `close took ${elapsed} ms`);
      assert.ok(elapsed > 4000, `closed at ${elapsed} ms: not a graceful close`);
      // The graceful part delivered the queued error before the teardown.
      assert.ok(
        received.includes("authentication_timeout"),
        "error frame was not delivered before the drain terminated the socket",
      );
    } finally {
      clearInterval(keepBusy);
    }
  } finally {
    socket.destroy();
    await stopRelay(isolated.child);
  }
});

test("expires offline endpoints after TTL and releases endpoint capacity", async () => {
  const isolated = await spawnRelay({
    MAX_ENDPOINTS: "1",
    ENDPOINT_CREATE_LIMIT: "10",
    ENDPOINT_OFFLINE_TTL_MS: "1000",
  });
  let first;
  let web;
  try {
    first = await registerDesktop(
      "endpoint_ttl_one",
      "ttl-token-one-000000000000000000001",
      "ttl-secret-one-00000000000000000001",
      isolated.wsUrl,
    );
    const connected = nextMessage(first.ws, "web_client_connected");
    web = await joinWeb(
      "endpoint_ttl_one",
      "ttl-token-one-000000000000000000001",
      {},
      isolated.wsUrl,
    );
    await connected;
    const offline = nextMessage(web.ws, "desktop_connection_state");
    // Round-36 review: the genuine TTL expiry must keep delivering the
    // server's own literal — the web client classifies endpoint_revoked by it
    // (wait-and-rejoin vs permanent revoke), and the intake normalization in
    // the revoke path must not leak into this server-generated path.
    const ttlRevoked = nextMessage(web.ws, "endpoint_revoked", 15000);
    first.ws.terminate();
    assert.equal((await offline).status, "offline");

    const retained = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
    assert.equal(retained.endpoint_count, 1);
    assert.equal(retained.desktop_offline_count, 1);

    await new Promise((resolve) => setTimeout(resolve, 1100));
    const expired = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
    assert.equal(expired.endpoint_count, 0);
    assert.equal((await ttlRevoked).reason, "desktop_offline_ttl_expired",
      "a genuine TTL expiry must carry the server's own literal so the web \
       client renders the wait-and-rejoin path, not the permanent revoke");
    await waitForClose(web.ws);

    const second = await registerDesktop(
      "endpoint_ttl_two",
      "ttl-token-two-000000000000000000002",
      "ttl-secret-two-00000000000000000002",
      isolated.wsUrl,
    );
    assert.equal(second.registered.endpoint_id, "endpoint_ttl_two");
    closeSocket(second.ws);
  } finally {
    closeSocket(web?.ws);
    closeSocket(first?.ws);
    await stopRelay(isolated.child);
  }
});

test("sweeps stranded state temp files at startup", async () => {
  const stateDirectory = join(testRoot, `tmp-sweep-${Date.now()}`);
  await mkdir(stateDirectory, { recursive: true });
  await writeFile(join(stateDirectory, "relay-state.json.999.deadbeef.tmp"), "partial write");
  await writeFile(join(stateDirectory, "unrelated.tmp"), "keep me");
  // A sibling state path extending this basename keeps its own writer's
  // temp files, and a bare basename.tmp is not a writer product either:
  // the sweep matches only basename.<pid>.<hex>.tmp.
  await writeFile(join(stateDirectory, "relay-state.json.backup.123.abcde.tmp"), "sibling partial write");
  await writeFile(join(stateDirectory, "relay-state.json.tmp"), "not a writer product");
  const isolated = await spawnRelay({
    PINVOU_REMOTE_STATE_PATH: join(stateDirectory, "relay-state.json"),
  });
  try {
    const survivors = new Set(await readdir(stateDirectory));
    assert.ok(!survivors.has("relay-state.json.999.deadbeef.tmp"), "stranded temp file not swept");
    assert.ok(survivors.has("unrelated.tmp"), "sweep removed an unrelated file");
    assert.ok(survivors.has("relay-state.json.backup.123.abcde.tmp"), "sweep removed a sibling path's temp file");
    assert.ok(survivors.has("relay-state.json.tmp"), "sweep removed a non-writer temp name");
  } finally {
    await stopRelay(isolated.child);
  }
});

test("a non-numeric heartbeat falls back instead of a 1 ms NaN tick", async (t) => {
  // setInterval(NaN) beats at 1 ms; on current Node it also prints no
  // warning, so the observable regression is the ping cadence itself: a
  // connected client must see no ping for a window that a 1 ms ticker blows
  // past immediately (the 15 s fallback's first ping lands far outside it).
  const isolated = await spawnRelay({ HEARTBEAT_INTERVAL_MS: "abc" });
  const ws = await openSocket(isolated.wsUrl);
  t.after(() => { closeSocket(ws); return stopRelay(isolated.child); });
  let pings = 0;
  ws.on("ping", () => { pings += 1; });
  await new Promise((resolve) => setTimeout(resolve, 1500));
  assert.equal(pings, 0, `garbage heartbeat produced ${pings} pings (1 ms NaN tick)`);
  // And the relay stays silent on stderr — a clean fallback prints nothing.
  assert.equal(isolated.errors(), "", "heartbeat fallback produced stderr");
  const health = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
  assert.equal(health.endpoint_count, 0);
});

test("clamps a sub-floor heartbeat to the five second floor", async (t) => {
  // A finite value below the floor must be clamped, not passed through or
  // replaced by the fallback. The clamp has two layers:
  //  1. Deterministic: the boot banner prints the effective value
  //     (`heartbeat=<n>ms`), which must already read 5000 — no wall clock.
  //  2. Behavioral: measure the cadence between two pings, which is
  //     phase-independent (the first ping can land anywhere in the cycle).
  //     The heartbeat timer starts when the relay process boots, so the
  //     first ping lands 0-5 s after the socket opens and the second 5 s
  //     later: the worst case is ~10 s.
  // An absolute CI budget turned this probe flaky on the merge queue: it
  // failed identically at a 30 s budget and again at 60 s (#973), because
  // the real failure mode is budget-invariant and two-process. If this test
  // process stalls >5 s while a ping is in flight, its auto-pong is late and
  // the relay terminates a client that misses one tick (the server.js
  // ping/terminate loop); the probe then sees no further pings no matter how
  // large the budget is. Three guards turn that failure into fast,
  // self-describing outcomes instead of a silent budget burn:
  //  - the deterministic banner assert below (the clamp itself needs no
  //    wall clock);
  //  - a close handler that surfaces a terminate immediately;
  //  - bounded retries: each attempt opens a fresh connection with a fresh
  //    pong budget, so one transient scheduling stall cannot fail the test;
  //    a per-attempt *idle* watchdog (reset by every observed ping) bounds
  //    each attempt instead of an absolute deadline. The cadence assertion
  //    itself is unchanged.
  // The probe also registers as a desktop before observing pings: the relay
  // arms a 10 s authentication deadline on every connection (server.js
  // WS_AUTH_TIMEOUT_MS) and clears it only when the client authenticates,
  // so an unauthenticated probe competes with a different timer — it is
  // closed after at most one ping exactly when the second 5 s tick would
  // land, and every retry repeats the same fixture conflict (review P2).
  // Registration clears the auth timer, so the idle watchdog is the only
  // attempt bound; the cadence window and bounds stay untouched.
  const isolated = await spawnRelay({ HEARTBEAT_INTERVAL_MS: "1000" });
  try {
    const bootedHeartbeat = /\bheartbeat=(\d+)ms/.exec(isolated.output());
    assert.ok(bootedHeartbeat, "boot banner does not print the heartbeat value");
    assert.equal(
      Number(bootedHeartbeat[1]), 5000,
      `relay booted with heartbeat=${bootedHeartbeat[1]}ms`
      + ` — the 1000 ms input was not clamped to the 5 s floor`,
    );
    const IDLE_BUDGET_MS = 30000;
    const MAX_PROBES = 3;
    const attempts = [];
    let cadence = null;
    for (let attempt = 1; attempt <= MAX_PROBES && cadence === null; attempt++) {
      const ws = await openSocket(isolated.wsUrl);
      t.after(() => closeSocket(ws));
      const pings = [];
      try {
        await new Promise((resolve, reject) => {
          // Every timer and listener must clear on either exit path: a
          // leftover timer would hold the test process open, a leftover
          // listener could reject the already-settled probe.
          let idleTimer;
          const cleanup = () => {
            clearTimeout(idleTimer);
            ws.off("ping", onPing);
            ws.off("close", onClose);
          };
          const armIdle = () => {
            clearTimeout(idleTimer);
            idleTimer = setTimeout(() => {
              cleanup();
              reject(new Error(
                `heartbeat pings stalled: saw ${pings.length} ping(s),`
                + ` none for ${IDLE_BUDGET_MS} ms (idle watchdog)`,
              ));
            }, IDLE_BUDGET_MS);
          };
          const onPing = () => {
            pings.push(performance.now());
            if (pings.length >= 2) {
              cleanup();
              resolve();
              return;
            }
            armIdle();
          };
          const onClose = (closeCode, closeReason) => {
            cleanup();
            // Attribute the close from its actual frame evidence (the close
            // event carries code and reason) before blaming the missed-pong
            // terminate: an authentication timeout would mean the probe
            // itself failed to register, not that the server's ping/terminate
            // loop fired (review P2).
            const code = typeof closeCode === "number" ? closeCode : "n/a";
            reject(new Error(
              `relay closed the socket after ${pings.length} ping(s)`
              + ` (close code ${code}, reason ${JSON.stringify(String(closeReason ?? ""))})`
              + ` — on an authenticated probe this reads like the missed-pong`
              + ` terminate (late pong under load)`,
            ));
          };
          ws.on("ping", onPing);
          ws.on("close", onClose);
          // Register first, then arm the watchdog only once the relay has
          // accepted the registration (its auth timer is cleared there);
          // a rejected registration fails the attempt through the same
          // close/error path instead of hanging on the idle budget.
          // Register first, then arm the watchdog only once the relay has
          // accepted the registration (its auth timer is cleared there);
          // a rejected registration fails the attempt through the same
          // close/error path instead of hanging on the idle budget.
          const registered = nextMessage(ws, "desktop_endpoint_registered", 5000);
          registered.then(armIdle, (error) => {
            cleanup();
            reject(error);
          });
          ws.send(JSON.stringify({
            v: 2,
            type: "desktop_endpoint_register",
            endpoint_id: `heartbeat_probe_${attempt}`,
            access_token: `heartbeat-probe-token-${String(attempt).padStart(22, "0")}`,
            desktop_secret: `heartbeat-probe-secret-${String(attempt).padStart(20, "0")}`,
          }));
        });
        cadence = pings[1] - pings[0];
      } catch (error) {
        attempts.push(`attempt ${attempt}: ${error.message}`);
        closeSocket(ws);
      }
    }
    assert.ok(cadence !== null,
      `no stable heartbeat probe connection in ${MAX_PROBES} attempts:`
      + ` ${attempts.join("; ")}`);
    assert.ok(cadence >= 4500 && cadence <= 9000,
      `heartbeat cadence ${Math.round(cadence)} ms — expected the 5 s floor`);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("tombstone capacity stays inside what the state limit can hold", async () => {
  // MAX_REVOKED_ENDPOINTS is clamped to what MAX_RELAY_STATE_BYTES can hold:
  // revocations past the clamp refuse through the normal capacity path instead
  // of persisting entries until the size check fails every further revoke.
  const isolated = await spawnRelay({
    MAX_RELAY_STATE_BYTES: "2048",
    MAX_REVOKED_ENDPOINTS: "100",
    ENDPOINT_CREATE_LIMIT: "100",
  });
  try {
    // The banner must expose the effective capacity: the clamp silently caps
    // a configured 100 down to what 2 KiB of state can hold (8), and an
    // operator otherwise cannot see the real value. The heartbeat and the
    // state cap are the same class of silently-altered knob.
    assert.match(isolated.output(), /\brevoked_capacity=8\b/);
    assert.match(isolated.output(), /\bheartbeat=5000ms\b/);
    assert.match(isolated.output(), /\bmax_relay_state=2048B\b/);
    for (let i = 0; i < 8; i += 1) {
      const endpointId = `endpoint_clamp_${String(i).padStart(2, "0")}`;
      const desktop = await registerDesktop(
        endpointId,
        `clamp-token-${String(i).padStart(22, "0")}`,
        `clamp-secret-${String(i).padStart(22, "0")}`,
        isolated.wsUrl,
      );
      desktop.ws.send(JSON.stringify({
        v: 2,
        type: "desktop_endpoint_revoke",
        endpoint_id: endpointId,
      }));
      assert.equal((await desktop.registered).endpoint_id, endpointId);
      await nextMessage(desktop.ws, "desktop_endpoint_revoked");
      await waitForClose(desktop.ws);
    }
    const over = await registerDesktop(
      "endpoint_clamp_over_capacity_x",
      "clamp-token-over-capacity-000000000x",
      "clamp-secret-over-capacity-00000000x",
      isolated.wsUrl,
    );
    over.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: "endpoint_clamp_over_capacity_x",
    }));
    const refusal = await nextMessage(over.ws, "error");
    // Capacity exhaustion gets its own code: it is an expected operational
    // condition, not a persistence failure, and must stay distinguishable
    // from a broken disk.
    assert.equal(refusal.code, "revoked_endpoint_capacity_reached");
    await waitForClose(over.ws);

    const persisted = JSON.parse(await readFile(isolated.statePath, "utf8"));
    assert.equal(persisted.revoked_endpoints.length, 8);
    // The refused endpoint stays registered and usable; only the tombstone
    // is missing.
    const health = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
    assert.equal(health.endpoint_count, 1);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("allows native and approved browser origins while rejecting other browser origins", async () => {
  const isolated = await spawnRelay({
    PINVOU_REMOTE_ALLOWED_WEB_ORIGINS: "https://trusted.example",
    WS_CONNECT_LIMIT: "20",
  });
  const sockets = [];
  try {
    assert.equal(
      await rejectedUpgrade(isolated.wsUrl, { origin: "https://evil.example" }),
      403,
    );
    sockets.push(await openSocket(isolated.wsUrl, { origin: "https://trusted.example" }));
    sockets.push(await openSocket(isolated.wsUrl, { origin: isolated.httpUrl }));
    sockets.push(await openSocket(isolated.wsUrl));
    // A comma-joined Origin (the runtime joins duplicate header lines) is
    // refused outright rather than parsed.
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      origin: "https://trusted.example,https://evil.example",
    }), 403);
  } finally {
    sockets.forEach(closeSocket);
    await stopRelay(isolated.child);
  }
});

test("rejects malformed browser origins even when the host matches", async () => {
  // The same-host fallback must not rescue a structurally invalid Origin:
  // the literal "null" origin (sandboxed documents) and a non-http(s) scheme
  // are refused before any host comparison, so an ftp URL spelling its own
  // host cannot ride the fallback into an upgrade.
  const sockets = [];
  try {
    sockets.push(await openSocket(wsUrl, { origin: httpUrl }));
    assert.equal(await rejectedUpgrade(wsUrl, { origin: "null" }), 403);
    assert.equal(await rejectedUpgrade(wsUrl, { origin: `ftp://127.0.0.1:${port}` }), 403);
    assert.equal(await rejectedUpgrade(wsUrl, { origin: "file:///etc/hosts" }), 403);
  } finally {
    sockets.forEach(closeSocket);
  }
});

test("rate limits websocket ingress by message count", async () => {
  const isolated = await spawnRelay({
    WS_INGRESS_MESSAGE_LIMIT: "2",
    WS_INGRESS_BYTE_LIMIT: "1048576",
  });
  let desktop;
  try {
    desktop = await registerDesktop(
      "endpoint_ingress_count",
      "ingress-count-token-0000000000000001",
      "ingress-count-secret-000000000000001",
      isolated.wsUrl,
    );
    const unsupported = nextMessage(desktop.ws, "error");
    desktop.ws.send(JSON.stringify({ v: 2, type: "unsupported-one" }));
    assert.equal((await unsupported).code, "unsupported_message_type");

    const limited = nextMessage(desktop.ws, "error");
    desktop.ws.send(JSON.stringify({ v: 2, type: "unsupported-two" }));
    assert.equal((await limited).code, "ingress_rate_limited");
    await waitForClose(desktop.ws);
  } finally {
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("rate limits websocket ingress by byte count", async () => {
  const isolated = await spawnRelay({
    WS_INGRESS_MESSAGE_LIMIT: "100",
    WS_INGRESS_BYTE_LIMIT: "1024",
  });
  let desktop;
  try {
    desktop = await registerDesktop(
      "endpoint_ingress_bytes",
      "ingress-bytes-token-0000000000000001",
      "ingress-bytes-secret-000000000000001",
      isolated.wsUrl,
    );
    const limited = nextMessage(desktop.ws, "error");
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "unsupported-large",
      padding: "x".repeat(1024),
    }));
    assert.equal((await limited).code, "ingress_rate_limited");
    await waitForClose(desktop.ws);
  } finally {
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("clamps payload and buffer floors so a legal 2 MiB response is forwarded", async () => {
  const isolated = await spawnRelay({
    MAX_PAYLOAD_BYTES: "1024",
    WS_MAX_BUFFERED_BYTES: "1024",
  });
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(
      "endpoint_buffer_high_water",
      "buffer-token-0000000000000000000001",
      "buffer-secret-000000000000000000001",
      isolated.wsUrl,
    );
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(
      "endpoint_buffer_high_water",
      "buffer-token-0000000000000000000001",
      {},
      isolated.wsUrl,
    );
    await connected;
    const snapshot = nextMessage(web.ws, "desktop_snapshot", 5000);
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_snapshot",
      payload: { text: "x".repeat(2 * 1024 * 1024) },
    }));
    assert.equal((await snapshot).payload.text.length, 2 * 1024 * 1024);
    assert.equal(web.ws.readyState, web.ws.OPEN);
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN);
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("caps concurrent websocket upgrades", async () => {
  const isolated = await spawnRelay({ MAX_WS_CONNECTIONS: "2", WS_CONNECT_LIMIT: "20" });
  let first;
  let second;
  try {
    first = await openSocket(isolated.wsUrl);
    second = await openSocket(isolated.wsUrl);
    assert.equal(await rejectedUpgrade(isolated.wsUrl), 503);
  } finally {
    closeSocket(first);
    closeSocket(second);
    await stopRelay(isolated.child);
  }
});

test("rate limits websocket upgrades per client", async () => {
  const isolated = await spawnRelay({ WS_CONNECT_LIMIT: "1", WS_CONNECT_WINDOW_MS: "60000" });
  let first;
  try {
    first = await openSocket(isolated.wsUrl);
    assert.equal(await rejectedUpgrade(isolated.wsUrl), 429);
  } finally {
    closeSocket(first);
    await stopRelay(isolated.child);
  }
});

test("caps endpoint creation while allowing an existing endpoint to reconnect", async () => {
  const isolated = await spawnRelay({ MAX_ENDPOINTS: "1", ENDPOINT_CREATE_LIMIT: "10" });
  let first;
  try {
    first = await registerDesktop(
      "endpoint_capacity_one",
      "capacity-token-one-0000000000000001",
      "capacity-secret-one-000000000000001",
      isolated.wsUrl,
    );
    first.ws.terminate();
    const denied = await openSocket(isolated.wsUrl);
    const deniedError = nextMessage(denied, "error");
    denied.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_register",
      endpoint_id: "endpoint_capacity_two",
      access_token: "capacity-token-two-0000000000000002",
      desktop_secret: "capacity-secret-two-000000000000002",
    }));
    assert.equal((await deniedError).code, "endpoint_capacity_reached");

    const reconnect = await registerDesktop(
      "endpoint_capacity_one",
      "capacity-token-one-0000000000000001",
      "capacity-secret-one-000000000000001",
      isolated.wsUrl,
    );
    assert.equal(reconnect.registered.endpoint_id, "endpoint_capacity_one");
    closeSocket(reconnect.ws);
  } finally {
    closeSocket(first?.ws);
    await stopRelay(isolated.child);
  }
});

test("rate limits new endpoint creation per client", async () => {
  const isolated = await spawnRelay({ ENDPOINT_CREATE_LIMIT: "1", ENDPOINT_CREATE_WINDOW_MS: "60000" });
  let first;
  try {
    first = await registerDesktop(
      "endpoint_rate_one",
      "rate-token-one-00000000000000000001",
      "rate-secret-one-000000000000000001",
      isolated.wsUrl,
    );
    const denied = await openSocket(isolated.wsUrl);
    const deniedError = nextMessage(denied, "error");
    denied.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_register",
      endpoint_id: "endpoint_rate_two",
      access_token: "rate-token-two-00000000000000000002",
      desktop_secret: "rate-secret-two-000000000000000002",
    }));
    assert.equal((await deniedError).code, "endpoint_creation_rate_limited");
  } finally {
    closeSocket(first?.ws);
    await stopRelay(isolated.child);
  }
});

test("proxy allowlist keeps local health checks available", async () => {
  const isolated = await spawnRelay({ PINVOU_REMOTE_ALLOWED_PROXY_IPS: "203.0.113.10" });
  try {
    const response = await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`);
    assert.equal(response.status, 200);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("rejects a duplicate version key before JSON.parse collapses it", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));
  // Last-wins parsing would turn each of these into a v2 frame; the wire-level
  // guard must reject them as bad_json instead, whether the repeated key is
  // spelled plainly, escaped, or sits in a nested object.
  for (const frame of [
    '{"v":1,"v":2,"type":"web_client_join"}',
    '{"\\u0076":1,"v":2,"type":"web_client_join"}',
    '{"v":2,"type":"web_client_join","args":[{"v":1,"v":2}]}',
  ]) {
    const error = nextMessage(ws, "error");
    ws.send(frame);
    assert.equal((await error).code, "bad_json", frame);
  }
});

test("a version-lookalike escape is not the version key", async (t) => {
  // \u0056 is "V", not "v": recognizing the escape spelling of the version
  // key must match the exact escape text, or a repeated lookalike would be
  // wrongly rejected (and a real dup hidden behind it). Each frame lands on
  // its own socket: a missing version key is rejected with a socket-closing
  // unsupported_protocol_version, unlike the send-only bad_json.
  {
    const ws = await openSocket();
    t.after(() => closeSocket(ws));
    const reply = nextMessage(ws, "error", 5000);
    ws.send('{"\\u0056":1,"\\u0056":2,"x":1}');
    assert.equal((await reply).code, "unsupported_protocol_version");
  }
  {
    const ws = await openSocket();
    t.after(() => closeSocket(ws));
    // A longer escape-bearing key that merely contains the escape spelling
    // as a substring of its raw text is likewise not the version key.
    const longer = nextMessage(ws, "error", 5000);
    ws.send('{"a\\u0076b":1,"a\\u0076b":2}');
    assert.equal((await longer).code, "unsupported_protocol_version");
  }
});

test("invalid or partially invalid proxy IP configuration fails startup instead of opening the allowlist", async () => {
  for (const variable of ["PINVOU_REMOTE_ALLOWED_PROXY_IPS", "PINVOU_REMOTE_TRUSTED_PROXY_IPS"]) {
    // The last value is a valid address padded past the IP text cap: length is
    // checked before trimming, so it must be rejected like any other garbage.
    // The zone-id values exercise the zone charset guard: an empty zone, a
    // colon inside it, and a second % are each outside [0-9A-Za-z._-].
    // The suffix values on dotted-quad and mapped spellings are the
    // inapplicable-zone rejects: a dotted quad never carries a zone (a bare
    // trailing % would slip past a zone-only emptiness check), and a mapped
    // spelling reduces to plain IPv4, so a validated suffix there would be
    // silently dropped instead of matched. The dotted-tail values are the
    // compression hole: isIP rejects
    // "1.2.3.4::" outright, and a naive dotted-quad conversion would place
    // the converted groups ahead of the "::" fill and accept a typo as a
    // routable entry (2a01:1.2.3.4:: -> 2a01:102::304).
    for (const value of [
      "not-an-ip", "127.0.0.1,not-an-ip", ",,,",
      `1.2.3.4${" ".repeat(140)}`,
      "1.2.3.4::", "2a01:1.2.3.4::",
      "fe80::1%", "fe80::1%a:b", "fe80::1%a%b",
      "1.2.3.4%", "1.2.3.4%eth0", "::ffff:1.2.3.4%eth0",
    ]) {
      await expectStartupFailure(
        { [variable]: value },
        `[relay-error] proxy_ip_configuration_invalid: ${variable}`,
        (isolated) => assert.doesNotMatch(isolated.output(), /pinvou remote relay listening/u),
      );
    }
  }
});

test("survives a websocket protocol violation that emits an error event", async () => {
  const isolated = await spawnRelay({});
  let ws;
  try {
    ws = await openSocket(isolated.wsUrl);
    // A frame over maxPayload makes ws emit "error" on the socket; without a
    // listener the unhandled event crashed the whole relay process.
    ws.send("x".repeat(4 * 1024 * 1024 + 8));
    await waitForClose(ws);
    // The containment must stay observable: one fixed line, no frame content.
    // The line reaches this process through a pipe that drains independently
    // of the close handshake, so wait for the evidence before asserting it.
    await waitForError(
      isolated,
      /\[relay-error\] websocket_protocol_violation code=WS_ERR_UNSUPPORTED_MESSAGE_LENGTH/u,
    );
    assert.match(
      isolated.errors(),
      /\[relay-error\] websocket_protocol_violation code=WS_ERR_UNSUPPORTED_MESSAGE_LENGTH/u,
    );
    const follower = await openSocket(isolated.wsUrl);
    closeSocket(follower);
    assert.equal(isolated.child.exitCode, null);
  } finally {
    closeSocket(ws);
    await stopRelay(isolated.child);
  }
});

test("rejects malformed Host headers instead of crashing", async () => {
  const isolated = await spawnRelay({});
  try {
    const httpBanner = await rawRequest(
      isolated.port,
      "GET /pinvou3/remote/healthz HTTP/1.1\r\n"
      + "Host: ::1:99999\r\n"
      + "Connection: close\r\n\r\n",
    );
    assert.match(httpBanner, /400 Bad Request/u);
    assert.match(httpBanner, /bad request/u);
    const upgradeBanner = await rawRequest(
      isolated.port,
      "GET /pinvou3/remote/ws HTTP/1.1\r\n"
      + "Host: ::1:99999\r\n"
      + "Upgrade: websocket\r\nConnection: Upgrade\r\n"
      + "Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n"
      + "Sec-WebSocket-Version: 13\r\n\r\n",
    );
    assert.match(upgradeBanner, /400 Bad Request/u);
    assert.match(upgradeBanner, /malformed host header/u);
    const follower = await openSocket(isolated.wsUrl);
    closeSocket(follower);
    assert.equal(isolated.child.exitCode, null);
  } finally {
    await stopRelay(isolated.child);
  }
});

// The deep frames below exercise the send() serialization guard, but open PR
// #781 adds an ingress wire-nesting cap (MAX_WIRE_NESTING_DEPTH = 128) that
// rejects any frame nested deeper than that as `bad_json` before JSON.parse.
// On a tree that includes #781 the cap fires first: the relay replies to the
// sender, keeps the sender open, and never touches the destination socket, so
// the destination-termination assertions in these tests do not apply there.
// The Merge Queue gates this branch against the combined tree, so probe the
// sender first. A `bad_json` error reply means the ingress cap handled the
// frame; verify that behavior and pass — on such a tree the send() guard this
// PR adds remains as defense-in-depth for frames that parse but cannot be
// serialized. Returning false means no reply arrived, i.e. the relay under
// test has no ingress cap and the frame reached the forward path, so the
// caller proceeds with the original assertions.
async function deepFrameRejectedAtIngress(sender, destination, isolated) {
  const error = await nextMessageOrTimeout(sender.ws, "error");
  if (!error) return false;
  assert.equal(error.code, "bad_json");
  assert.equal(isolated.child.exitCode, null);
  assert.equal(isolated.child.signalCode, null);
  // #781 rejects the frame without closing anything: both sockets stay open.
  assert.equal(sender.ws.readyState, sender.ws.OPEN);
  assert.equal(destination.ws.readyState, destination.ws.OPEN);
  await expectStillOpen(destination.ws);
  return true;
}

test("survives a web frame the relay cannot serialize and keeps the desktop reconnectable", async () => {
  const isolated = await spawnRelay();
  const endpointId = `endpoint_deep_request_${Date.now()}`;
  const accessToken = "access-token-deep-request-0000000000001";
  const desktopSecret = "desktop-secret-deep-request-000000000001";
  try {
    const desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl);
    const connected = nextMessage(desktop.ws, "web_client_connected");
    const web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    // ~120 KB, far below the 4 MiB ingress cap, but 20000 levels deep:
    // JSON.parse accepts it while JSON.stringify in send() cannot.
    const deepArgs = `${'{"a":'.repeat(20000)}1${"}".repeat(20000)}`;
    web.ws.send(
      `{"v":2,"type":"rpc_request","id":"deep","client_request_id":"deep",`
      + `"command":"list_sessions","args":${deepArgs}}`,
    );

    if (await deepFrameRejectedAtIngress(web, desktop, isolated)) return;

    // The unserializable destination socket is terminated; the sending web
    // socket stays open and the frame is dropped without an error reply.
    await waitForClose(desktop.ws);
    assert.equal(web.ws.readyState, web.ws.OPEN);
    await expectNoMessage(web.ws, "error");
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);

    // The endpoint still works: the desktop reconnects onto the same lease
    // and a normal round-trip completes.
    const reconnected = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl);
    assert.equal(reconnected.registered.lease_id, web.joined.lease_id);
    const forwarded = nextMessage(reconnected.ws, "rpc_request");
    web.ws.send(JSON.stringify({
      v: 2,
      type: "rpc_request",
      id: "after-deep",
      client_request_id: "after-deep",
      command: "list_sessions",
      args: { offset: 1 },
    }));
    assert.equal((await forwarded).id, "after-deep");
    const response = nextMessage(web.ws, "rpc_response");
    reconnected.ws.send(JSON.stringify({
      v: 2,
      type: "rpc_response",
      id: "after-deep",
      ok: true,
      result: [],
    }));
    assert.equal((await response).id, "after-deep");
    assert.equal(isolated.child.exitCode, null);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("attributes trusted-proxy connections to the rightmost forwarded address", async () => {
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "2",
    WS_CONNECT_WINDOW_MS: "60000",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "127.0.0.1",
  });
  let first;
  let second;
  let own;
  let mapped;
  try {
    // A garbage mapped prefix and a valid item followed by a junk final item
    // both normalize to nothing: the connection must collapse onto the peer
    // address instead of attacker-chosen junk.
    first = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "::ffff:not-an-ip" } });
    second = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": `1.2.3.4, ${"a".repeat(200)}` } });
    // The peer bucket is now full, so a connection with no XFF is rejected...
    assert.equal(await rejectedUpgrade(isolated.wsUrl), 429);
    // ...and so is one whose only forwarded item is a dotted quad carrying a
    // zone suffix: a suffix cannot apply to a dotted quad, so the item must
    // collapse onto the full peer bucket instead of minting the bare address
    // as a fresh identity.
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "1.2.3.4%" },
    }), 429);
    // ...and so is one whose header exceeds the forwarded-header cap, even
    // though its final item is a perfectly valid address.
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": `${"a".repeat(4200)}, 1.2.3.4` },
    }), 429);
    // ...while a valid forwarded address still gets its own bucket, which the
    // IPv4-mapped spelling of the same address shares.
    own = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "198.51.100.7" } });
    mapped = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "::ffff:198.51.100.7" } });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "198.51.100.7" },
    }), 429);
  } finally {
    closeSocket(first);
    closeSocket(second);
    closeSocket(own);
    closeSocket(mapped);
    await stopRelay(isolated.child);
  }
});

test("matches proxy and forwarded addresses case-insensitively", async () => {
  // A valid-but-non-canonical spelling must still trust the proxy: IPv6 text
  // case carries no meaning, and a silently dead trust entry collapses every
  // client behind the proxy into one shared bucket.
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "1",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "::FFFF:127.0.0.1",
  });
  let first;
  let second;
  try {
    first = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "198.51.100.9" } });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "198.51.100.9" },
    }), 429);
    second = await openSocket(isolated.wsUrl);
  } finally {
    closeSocket(first);
    closeSocket(second);
    await stopRelay(isolated.child);
  }
});

test("folds case in forwarded address text before bucketing", async () => {
  // Case folding must cover header-derived text, not only configured
  // entries: otherwise one uppercase-spelled forwarded address opens a
  // second bucket for the address its lowercase spelling already filled.
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "1",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "127.0.0.1",
  });
  let first;
  try {
    first = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "2001:DB8::25" } });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "2001:db8::25" },
    }), 429);
  } finally {
    closeSocket(first);
    await stopRelay(isolated.child);
  }
});

test("the forwarded-header cap is exact at 4096 characters", async () => {
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "1",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "127.0.0.1",
  });
  let plain;
  let atCap;
  try {
    plain = await openSocket(isolated.wsUrl);
    // Exactly at the cap the final item still attributes.
    const atCapHeader = `${"a".repeat(4087)}, 1.2.3.4`;
    assert.equal(atCapHeader.length, 4096);
    atCap = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": atCapHeader } });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": atCapHeader },
    }), 429);
    // One character past the cap collapses onto the peer, whose bucket is
    // already full: the request must be refused even though its final item
    // names a fresh address.
    const overCapHeader = `${"a".repeat(4088)}, 1.2.3.5`;
    assert.equal(overCapHeader.length, 4097);
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": overCapHeader },
    }), 429);
  } finally {
    closeSocket(plain);
    closeSocket(atCap);
    await stopRelay(isolated.child);
  }
});

test("shuts down with exit code 0 on repeated SIGTERM and on SIGINT", async (t) => {
  // On Windows Node delivers these signals by force-terminating the child
  // without running its JavaScript shutdown handler, so the graceful-exit
  // contract is only assertable where the handler runs; termination itself
  // is asserted on every platform.
  const graceful = process.platform !== "win32";
  for (const [signal, repeats] of [["SIGTERM", 2], ["SIGINT", 3]]) {
    const isolated = await spawnRelay({});
    let ws;
    try {
      ws = await openSocket(isolated.wsUrl);
      // Repeated delivery must still end in exit 0, never in death by
      // signal: the guard makes shutdown idempotent and the handler stays
      // registered.
      for (let i = 0; i < repeats; i += 1) isolated.child.kill(signal);
      await waitForExit(isolated.child, 5000);
      if (graceful) {
        assert.equal(isolated.child.exitCode, 0);
        assert.equal(isolated.child.signalCode, null);
      } else {
        assert.ok(
          isolated.child.exitCode !== null || isolated.child.signalCode !== null,
          "relay did not terminate",
        );
      }
      // No bind-address echo in any wording: the banner reports limits only,
      // so neither the historical "listening on <url>" nor any other URL
      // form may reappear.
      assert.doesNotMatch(isolated.output(), /listening on /u);
      assert.doesNotMatch(isolated.output(), /https?:\/\//u);
    } finally {
      closeSocket(ws);
      await stopRelay(isolated.child);
    }
  }
});

test("configuration errors do not echo the offending value", async () => {
  // Both parseOriginSet failure shapes: a parseable origin with a forbidden
  // scheme, and text that fails URL construction outright. The failure is one
  // fixed [relay-error] line: no stack, no offending value.
  const cases = [
    ["https://good.example, ftp://evil.example", "invalid browser WebSocket origin"],
    ["not a url", "invalid PINVOU_REMOTE_ALLOWED_WEB_ORIGINS entry"],
  ];
  for (const [value, message] of cases) {
    await expectStartupFailure(
      { PINVOU_REMOTE_ALLOWED_WEB_ORIGINS: value },
      `[relay-error] ${message}`,
      (isolated) => assert.ok(!isolated.errors().includes(value), "offending origin echoed into stderr"),
    );
  }
});

test("an invalid PORT reports the fixed line instead of a stack", async () => {
  // listen() validates the port synchronously, so an invalid value dies
  // inside the call with a RangeError whose stack prints the module path.
  for (const value of ["abc", "99999", "-1", "1.5", "0"]) {
    await expectStartupFailure(
      { PORT: value },
      "[relay-error] invalid PORT: use an integer from 1 to 65535",
    );
  }
});

test("relay state load failures surface a fixed message without paths", async (t) => {
  if (process.platform === "win32") {
    t.skip("Windows maps stat through a regular file to ENOENT, not ENOTDIR");
    return;
  }
  // A regular file where a directory is expected makes stat() fail with
  // ENOTDIR, whose message and `path` property both carry the full state path;
  // only a fixed code plus the errno name may reach stderr.
  const blocker = join(testRoot, `state-blocker-${Date.now()}`);
  await writeFile(blocker, "not-a-directory");
  const statePath = join(blocker, "relay-state.json");
  await expectStartupFailure(
    { PINVOU_REMOTE_STATE_PATH: statePath },
    "[relay-error] relay_state_load_failed code=ENOTDIR",
  );
});

test("a state above the clamped capacity loads and refuses only new revocations", async () => {
  // The tombstone clamp ties MAX_REVOKED_ENDPOINTS to MAX_RELAY_STATE_BYTES.
  // A state file accumulated above the clamp must still load — the size
  // limit is the real bound, every loaded tombstone stays enforced, and
  // refusing to start would brick the relay on a valid file. Only new
  // revocations are refused, with the capacity code instead of a persistence
  // failure.
  const statePath = join(testRoot, `clamped-state-${Date.now()}.json`);
  const entries = [];
  for (let i = 0; i < 9; i += 1) {
    entries.push({ endpoint_id: `clamp${i}`, revoked_at: "2026-01-01T00:00:00Z" });
  }
  await writeFile(statePath, JSON.stringify({ version: 1, revoked_endpoints: entries }));
  const isolated = await spawnRelay({
    PINVOU_REMOTE_STATE_PATH: statePath,
    MAX_RELAY_STATE_BYTES: "2048",
    ENDPOINT_CREATE_LIMIT: "100",
  });
  try {
    assert.match(isolated.output(), /revoked_endpoints=9/u);
    const desktop = await registerDesktop(
      "endpoint_clamped_capacity_x",
      "clamped-token-0000000000000000000x",
      "clamped-secret-000000000000000000x",
      isolated.wsUrl,
    );
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: "endpoint_clamped_capacity_x",
    }));
    const refusal = await nextMessage(desktop.ws, "error");
    assert.equal(refusal.code, "revoked_endpoint_capacity_reached");
    await waitForClose(desktop.ws);
    const persisted = JSON.parse(await readFile(statePath, "utf8"));
    assert.equal(persisted.revoked_endpoints.length, 9);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("rejects a web frame whose envelope would exceed the desktop bound with frame_too_large", async () => {
  const isolated = await spawnRelay();
  const endpointId = `endpoint_envelope_${Date.now()}`;
  const accessToken = "access-token-envelope-000000000000001";
  const desktopSecret = "desktop-secret-envelope-00000000000001";
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl, {
      maxPayload: 4 * 1024 * 1024 - 64 * 1024,
    });
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    // Larger than the desktop bound yet smaller than the ingress cap: this
    // used to pass ingress and then exceed the desktop tungstenite bound after
    // forwarding, forcing the desktop to drop (self-healing but a visible
    // flash); it is now rejected before forwarding with an explicit
    // frame_too_large based on the real encoded length.
    const pad = "x".repeat(4_150_000);
    web.ws.send(JSON.stringify({ v: 2, type: "rpc_request", request_id: "req-big", command: "chat", args: { pad } }));

    const rejected = await nextMessage(web.ws, "error");
    assert.equal(rejected.code, "frame_too_large");
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN,
      "the desktop socket must not be disturbed by the oversized web frame");
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);

    // The same web session must still forward normally afterwards (the error
    // is frame-level, it does not cut the link) — a positive assertion:
    // client_ready must truly reach the desktop, rather than relying only on a
    // negative "no error" assertion.
    const readyReceived = nextMessage(desktop.ws, "client_ready");
    web.ws.send(JSON.stringify({ v: 2, type: "client_ready", stream_epoch: "epoch-b", after_seq: 0 }));
    const ready = await readyReceived;
    assert.equal(ready.stream_epoch, "epoch-b");
    await expectNoMessage(desktop.ws, "error");
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("rejects a web frame whose encoded forward expands past the desktop bound", async () => {
  // Round-17 review correction: JSON re-serialization inflates numeric
  // literals — the 4-byte `1e20` re-encodes as a 21-digit exact decimal
  // (+17 bytes per element). Build a frame whose raw bytes sit far below the
  // ingress cap (the old raw-plus-headroom approximation gate passes it
  // directly) but whose forwarded encoding expands past the desktop bound;
  // the gate measures the real encoded length, so it must reject with
  // frame_too_large while the desktop stays connected.
  const isolated = await spawnRelay();
  const endpointId = `endpoint_expand_${Date.now()}`;
  const accessToken = "access-token-expand-0000000000000001";
  const desktopSecret = "desktop-secret-expand-000000000000001";
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl, {
      maxPayload: 4 * 1024 * 1024 - 64 * 1024,
    });
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    const base = { v: 2, type: "rpc_request", request_id: "req-expand", command: "chat", args: { nums: [] } };
    const overhead = Buffer.byteLength(JSON.stringify(base));
    // Per element, raw `1e20,` = 5 bytes → re-encoded after parsing,
    // `100000000000000000000,` = 22 bytes: derive the element count backwards
    // from the encoded side so the encoding crosses the desktop bound while
    // the raw bytes (≈ 23% of the encoding) stay far below the ingress cap.
    // The literals must be spliced into the wire frame as text
    // (JSON.stringify would emit the 21-digit decimal directly, so the
    // expansion could not happen).
    const elementCount = Math.ceil((4 * 1024 * 1024 - 64 * 1024 + 4096 - overhead) / 22);
    const elementText = Array.from({ length: elementCount }, () => "1e20").join(",");
    const frame = JSON.stringify(base).replace('"nums":[]', `"nums":[${elementText}]`);
    assert.equal(frame.includes("1e20"), true,
      "the raw frame must carry exponential literals (the expansion vector)");
    assert.equal(Buffer.byteLength(frame) < 4 * 1024 * 1024, true,
      "the raw frame must pass the ingress payload cap");
    const expanded = Buffer.byteLength(JSON.stringify(JSON.parse(frame)));
    assert.equal(expanded > 4 * 1024 * 1024 - 64 * 1024, true,
      "the re-serialized encoding must exceed the desktop bound");

    web.ws.send(frame);
    const rejected = await nextMessage(web.ws, "error");
    assert.equal(rejected.code, "frame_too_large",
      "the gate must measure the forwarded encoding, not the raw bytes");
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN,
      "the desktop socket must not be disturbed by the expanding web frame");
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);

    // Round-18 review: "desktop undisturbed" previously sampled only
    // readyState — add a real forwarding assertion on the same terms as the
    // envelope test: after the rejection, a legitimate frame from the same web
    // session must still reach the desktop in full (the error is frame-level,
    // it does not cut the link).
    const readyReceived = nextMessage(desktop.ws, "client_ready");
    web.ws.send(JSON.stringify({ v: 2, type: "client_ready", stream_epoch: "epoch-expansion", after_seq: 0 }));
    const ready = await readyReceived;
    assert.equal(ready.stream_epoch, "epoch-expansion");
    await expectNoMessage(desktop.ws, "error");
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("forwards a near-bound legal web frame to the desktop (positive control against bound drift)", async () => {
  // Round-20 review (S09): the two gate tests only pinned the
  // under-blocking direction (letting an oversized frame through = red); a
  // downward drift of the bound constant (mistakenly changed to 1 MiB ⇒ every
  // legal web→desktop frame between 1 MiB and the bound rejected as
  // frame_too_large) previously kept the whole suite green — there was no
  // "near the bound yet still legal" positive control. Send an rpc_request
  // whose raw bytes and forwarded encoding both fall between the ingress cap
  // and the desktop bound, and assert the desktop receives it in full.
  const isolated = await spawnRelay();
  const endpointId = `endpoint_nearbound_${Date.now()}`;
  const accessToken = "access-token-nearbound-000000000000001";
  const desktopSecret = "desktop-secret-nearbound-00000000000001";
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl, {
      maxPayload: 4 * 1024 * 1024 - 64 * 1024,
    });
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    const base = { v: 2, type: "rpc_request", request_id: "req-nearbound", command: "chat", args: { pad: "" } };
    const overhead = Buffer.byteLength(JSON.stringify(base));
    // Target: forwarded encoding ≈ desktop bound − 16 KiB (headroom for the
    // forwarding envelope contending with heartbeats); the raw bytes (ASCII
    // pad, no re-encoding expansion) sit far below the ingress cap and far
    // above any plausibly misconfigured drifted-down bound.
    const target = 4 * 1024 * 1024 - 64 * 1024 - 16 * 1024;
    const pad = "x".repeat(target - overhead);
    const frame = JSON.stringify({ ...base, args: { pad } });
    const encoded = Buffer.byteLength(JSON.stringify(JSON.parse(frame)));
    assert.equal(encoded < 4 * 1024 * 1024 - 64 * 1024, true,
      "the forwarded encoding must stay under the desktop bound");
    assert.equal(Buffer.byteLength(frame) > 1024 * 1024, true,
      "the frame must sit far above any plausible drifted-down bound");

    const received = nextMessage(desktop.ws, "rpc_request");
    web.ws.send(frame);
    const rpc = await received;
    assert.equal(rpc.request_id, "req-nearbound",
      "a near-bound legal frame must reach the desktop intact");
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN,
      "the desktop socket must stay open across the near-bound forward");
    await expectNoMessage(web.ws, "error");
    await expectNoMessage(desktop.ws, "error");
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("pins the server bound to within 1 KiB of the desktop bound on both sides", async () => {
  // Round-27 review m9: quantify the blind window of the existing gate tests —
  // a downward drift within −16 KiB (the near-bound control leg sits at
  // bound−16KiB) stayed green, and an upward drift was only observed at +4 KiB
  // (the expand test). The ±1 KiB pair squeezes the blind window to 1 KiB: a
  // downward drift ≥1 KiB ⇒ the legal bound−1KiB frame is rejected as
  // frame_too_large (negative leg red);
  // an upward drift ≥1 KiB ⇒ the oversized bound+1KiB frame is let through and
  // the desktop tungstenite force-drops it at its own 4 MiB−64KiB maxPayload
  // (positive leg red).
  const isolated = await spawnRelay();
  const endpointId = `endpoint_1kib_${Date.now()}`;
  const accessToken = "access-token-1kib-00000000000000001";
  const desktopSecret = "desktop-secret-1kib-0000000000000001";
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl, {
      maxPayload: 4 * 1024 * 1024 - 64 * 1024,
    });
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    const bound = 4 * 1024 * 1024 - 64 * 1024;
    const make = (request_id, size) => {
      const base = { v: 2, type: "rpc_request", request_id, command: "chat", args: { pad: "" } };
      const overhead = Buffer.byteLength(JSON.stringify(base));
      // Raw and forwarded encoding are identical (ASCII pad, no re-encoding
      // expansion), and the construction error was measured and corrected to
      // within ±8 bytes — the ±1 KiB assertions are insensitive to that
      // residual.
      return JSON.stringify({ ...base, args: { pad: "x".repeat(size - overhead) } });
    };

    // Negative leg: bound−1 KiB must pass (a bound drifted down ≥1 KiB would
    // wrongly refuse it).
    const legal = make("req-1kib-under", bound - 1024);
    const received = nextMessage(desktop.ws, "rpc_request");
    web.ws.send(legal);
    const rpc = await received;
    assert.equal(rpc.request_id, "req-1kib-under",
      "a bound-1KiB frame must reach the desktop; a >=1KiB downward bound drift refuses it");
    await expectNoMessage(web.ws, "error");

    // Positive leg: bound+1 KiB must be rejected as frame_too_large (a drift
    // up ≥1 KiB would let it through).
    const oversized = make("req-1kib-over", bound + 1024);
    web.ws.send(oversized);
    const rejected = await nextMessage(web.ws, "error");
    assert.equal(rejected.code, "frame_too_large",
      "a bound+1KiB frame must be refused; a >=1KiB upward bound drift forwards it and the desktop kills the socket");
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN,
      "the desktop socket must not be disturbed by the refused frame");
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

// Strip closed /* */ block comments the way the Rust-side
// `strip_closed_block_comments` helper (platform/test_support.rs) does:
// depth-tracked so a future nested block comment in the pinned source
// cannot fool the needle match (a first-closer freeze leaves
// inner-comment text alive and a crafted decoy can false-match a ^…$m
// needle), newline-count preservation (collapsing a multi-line comment to
// one space could merge the pinned line into its predecessor and silently
// break the match), and unterminated blocks kept verbatim as
// compile-error territory. relay_client.rs itself carries no block
// comments today, so the depth tracking is prophylactic — the nesting test
// below is what binds it. Round-33 review: ported from the first-closer
// single-space variant after a nested decoy was shown to survive it.
const stripClosedBlockComments = (text) => {
  let out = "";
  let index = 0;
  while (index < text.length) {
    const open = text.indexOf("/*", index);
    if (open === -1) {
      out += text.slice(index);
      break;
    }
    let depth = 1;
    let scan = open + 2;
    let closeEnd = -1;
    while (depth > 0) {
      const nextOpen = text.indexOf("/*", scan);
      const nextClose = text.indexOf("*/", scan);
      if (nextClose === -1) {
        break;
      }
      if (nextOpen !== -1 && nextOpen < nextClose) {
        depth += 1;
        scan = nextOpen + 2;
      } else {
        depth -= 1;
        if (depth === 0) {
          closeEnd = nextClose + 2;
        } else {
          scan = nextClose + 2;
        }
      }
    }
    if (closeEnd === -1) {
      out += text.slice(index, open + 2);
      index = open + 2;
      continue;
    }
    out += text.slice(index, open);
    const inner = text.slice(open + 2, closeEnd - 2);
    out += "\n".repeat((inner.match(/\n/g) || []).length);
    index = closeEnd;
  }
  return out;
};

test("pins the desktop inbound bound byte-equal to the relay's DESKTOP_MAX_FRAME_BYTES", async () => {
  // Round-25 review MAJOR-4: the relay_client.rs comment claims the byte
  // equality is "verified in both directions by the relay gate tests", but the
  // gate tests only inline their own literal copies and never read the Rust
  // source — server-side drift is backstopped by the gate tests above, while
  // desktop-side drift went unobserved (the equality is the operative
  // contract). This pin asserts the Rust constant directly: if the desktop
  // MAX_INBOUND_TEXT_BYTES drifts away from 4 MiB − 64 KiB the suite goes red,
  // and the comment's "verified in both directions" becomes true.
  const rust = await readFile(
    join(
      dirname(fileURLToPath(import.meta.url)),
      "..",
      "..",
      "pinvou3-app",
      "src-tauri",
      "src",
      "features",
      "remote_control",
      "relay_client.rs",
    ),
    "utf8",
  );
  // Round-27 review m8: filter pure comment lines before matching — a bare
  // match is blind to the "constant changed, some comment still quotes the old
  // line" drift (the same posture as the Rust-side comment_filtered);
  // line-start anchoring (^…$ multiline) also makes a prefix reordering (e.g.
  // pub const) mismatch, freezing spelling as strongly as the value.
  // Round-31 review: strip comments before matching — a block-commented
  // decoy line starting at column 0 would otherwise still satisfy the ^…$m
  // needle. Round-33 review: the stripper is the hoisted depth-tracking port
  // of the Rust helper (see its definition above); the first-closer variant
  // that stood here left nested-comment decoys alive. Round-36 review: the
  // passes compose in the Rust helper's order (whole-line filter first,
  // block strip second) — the previous reverse order let a `//`-commented-out
  // `/*` marker make the block pass eat live code past the decoy closer.
  const rustCode = stripClosedBlockComments(
    rust
      .split('\n')
      .filter((line) => {
        const trimmed = line.trimStart();
        return !(trimmed.startsWith('//') || trimmed.startsWith('///'));
      })
      .join('\n'),
  );
  assert.match(
    rustCode,
    /^const MAX_INBOUND_TEXT_BYTES: usize = \(4 \* 1024 \* 1024\) - \(64 \* 1024\);$/m,
    "the desktop MAX_INBOUND_TEXT_BYTES must stay byte-equal to server.js \
     DESKTOP_MAX_FRAME_BYTES (4 MiB - 64 KiB): the relay pre-check rejects \
     at this bound and tungstenite kills the connection one byte past it, \
     so desktop-side drift silently resurrects the round-15 reconnect flap",
  );
});

test("strips nested block comments and preserves newlines like the Rust helper", () => {
  // Round-33 review: this pins the stripper itself. The first-closer variant
  // that stood here failed both assertions: a fully-commented nested block
  // (valid Rust — block comments nest) left the decoy line alive, so a
  // crafted decoy could satisfy the byte-equal ^…$m needle; and a stripped
  // span collapsed to one space, so a future multi-line comment directly
  // before the pinned line merged it into the previous line and broke the
  // match. Both behaviors mirror platform/test_support.rs's
  // strip_closed_block_comments, the helper the Rust-side pins rely on.
  assert.deepEqual(
    stripClosedBlockComments("/* outer /* inner */ DECOY */ const X = 1;"),
    " const X = 1;",
    "a nested closed block must strip through its outer closer, decoy included",
  );
  assert.equal(
    stripClosedBlockComments("/* alpha\nbeta\ngamma */ const Y = 2;"),
    "\n\n const Y = 2;",
    "a multi-line comment must preserve its newline count so the pinned line \
     keeps its own line",
  );
  assert.equal(
    stripClosedBlockComments("keep /* unterminated forever"),
    "keep /* unterminated forever",
    "an unterminated block is kept verbatim (compile-error territory)",
  );
});

test("clamps an oversized revoke reason before the revoked frames reach any desktop", async () => {
  // Round-31 review: the server ingress cap is 4 MiB while the desktop inbound
  // bound is 4 MiB − 64 KiB, so a revoke reason sized into that 64 KiB window
  // passes ingress and — unclamped — pushes the desktop_endpoint_revoked /
  // endpoint_revoked teardown frames past the revoked desktop's own bound,
  // killing its socket with a capacity error instead of the graceful 4003
  // policy close. The clamp at intake keeps every teardown frame small; this
  // test drives the cross-endpoint shape (desktop A revokes endpoint B with
  // B's secret) so the frame under test is B's desktop inbound direction.
  const isolated = await spawnRelay();
  const suffix = Date.now();
  const accessToken = `access-token-revreason-${suffix}-000001`;
  const secretA = `desktop-secret-revreason-a-${suffix}-001`;
  const secretB = `desktop-secret-revreason-b-${suffix}-001`;
  let desktopA;
  let desktopB;
  let webB;
  try {
    desktopA = await registerDesktop(`endpoint_revr_a_${suffix}`, accessToken, secretA, isolated.wsUrl);
    desktopB = await registerDesktop(`endpoint_revr_b_${suffix}`, accessToken, secretB, isolated.wsUrl, {
      maxPayload: 4 * 1024 * 1024 - 64 * 1024,
    });
    const connectedB = nextMessage(desktopB.ws, "web_client_connected");
    webB = await joinWeb(`endpoint_revr_b_${suffix}`, accessToken, {}, isolated.wsUrl);
    await connectedB;

    // Sized so the revoke request passes the 4 MiB ingress cap while its
    // unclamped echo would exceed the 4 MiB − 64 KiB desktop bound. All three
    // waiters attach before the send: teardownEndpoint notifies the requester
    // first, then the web client, then the revoked desktop — a waiter created
    // after an earlier await would miss its already-delivered frame. Timeouts
    // are generous: the tombstone persist plus a ~4 MB frame parse can
    // legitimately exceed the 3 s default on a loaded machine.
    const oversizedReason = "r".repeat(4_150_000);
    const revokedB = nextMessage(desktopB.ws, "desktop_endpoint_revoked", 15000);
    const answerA = nextMessage(desktopA.ws, "desktop_endpoint_revoked", 15000);
    const webNotice = nextMessage(webB.ws, "endpoint_revoked", 15000);
    desktopA.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: `endpoint_revr_b_${suffix}`,
      desktop_secret: secretB,
      reason: oversizedReason,
    }));

    const tornDown = await revokedB;
    assert.equal(tornDown.reason, "revoked",
      "an oversized revoke reason must be clamped at intake; the verbatim echo \
       would exceed the revoked desktop's inbound bound and kill its socket");
    assert.ok(
      Buffer.byteLength(JSON.stringify(tornDown)) <= 4 * 1024 * 1024 - 64 * 1024,
      "the teardown frame delivered to the revoked desktop must stay inside its bound",
    );

    const requesterCopy = await answerA;
    assert.equal(requesterCopy.reason, "revoked",
      "the requester's copy must carry the same clamped reason");
    assert.equal(desktopA.ws.readyState, desktopA.ws.OPEN,
      "a cross-endpoint revoker keeps its own socket");

    const notice = await webNotice;
    assert.equal(notice.reason, "revoked",
      "the web client's notice must carry the clamped reason too");
  } finally {
    closeSocket(webB?.ws);
    closeSocket(desktopA?.ws);
    closeSocket(desktopB?.ws);
    await stopRelay(isolated.child);
  }
});

test("normalizes the reserved TTL-expiry literal out of a client-supplied revoke reason", async () => {
  // Round-36 review: `desktop_offline_ttl_expired` is the server's own
  // expireEndpoint literal, and web clients classify endpoint_revoked frames
  // by it (wait-and-rejoin vs permanent revoke). A manual revoker supplying
  // that literal would otherwise produce frames indistinguishable from benign
  // TTL expiry, sending the phone into the retry loop against a tombstoned
  // endpoint. The intake clamp normalizes it to the default; the genuine
  // server-generated TTL path keeps the literal (pinned by the TTL expiry
  // test above).
  const isolated = await spawnRelay();
  const suffix = Date.now();
  const accessToken = `access-token-ttlreason-${suffix}-000001`;
  const secretA = `desktop-secret-ttlreason-a-${suffix}-001`;
  const secretB = `desktop-secret-ttlreason-b-${suffix}-001`;
  let desktopA;
  let desktopB;
  let webB;
  try {
    desktopA = await registerDesktop(`endpoint_ttlr_a_${suffix}`, accessToken, secretA, isolated.wsUrl);
    desktopB = await registerDesktop(`endpoint_ttlr_b_${suffix}`, accessToken, secretB, isolated.wsUrl);
    const connectedB = nextMessage(desktopB.ws, "web_client_connected");
    webB = await joinWeb(`endpoint_ttlr_b_${suffix}`, accessToken, {}, isolated.wsUrl);
    await connectedB;

    const revokedB = nextMessage(desktopB.ws, "desktop_endpoint_revoked", 15000);
    const answerA = nextMessage(desktopA.ws, "desktop_endpoint_revoked", 15000);
    const webNotice = nextMessage(webB.ws, "endpoint_revoked", 15000);
    desktopA.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: `endpoint_ttlr_b_${suffix}`,
      desktop_secret: secretB,
      reason: "desktop_offline_ttl_expired",
    }));

    const tornDown = await revokedB;
    assert.equal(tornDown.reason, "revoked",
      "the reserved TTL-expiry literal must be normalized out of a \
       client-supplied revoke reason");
    const requesterCopy = await answerA;
    assert.equal(requesterCopy.reason, "revoked",
      "the requester's copy must carry the normalized reason too");
    const notice = await webNotice;
    assert.equal(notice.reason, "revoked",
      "the web client must see the normalized reason so a manual revocation \
       renders the permanent revoked card, not the TTL retry path");
  } finally {
    closeSocket(webB?.ws);
    closeSocket(desktopA?.ws);
    closeSocket(desktopB?.ws);
    await stopRelay(isolated.child);
  }
});

test("truncates the echoed type in unsupported_message_type inside the desktop bound", async () => {
  // Round-31 review: the unsupported-type error is sent back to the desktop
  // sender; a full-length echo of a near-ingress-cap type would exceed the
  // desktop's own 4 MiB − 64 KiB inbound bound (ingress allows 4 MiB) and
  // kill its socket. The echo truncates at 64 characters.
  const isolated = await spawnRelay();
  const endpointId = `endpoint_typeecho_${Date.now()}`;
  const accessToken = "access-token-typeecho-000000000000001";
  const desktopSecret = "desktop-secret-typeecho-00000000001";
  let desktop;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl, {
      maxPayload: 4 * 1024 * 1024 - 64 * 1024,
    });

    // Passes the 4 MiB ingress cap; an unclamped echo would not fit the
    // desktop bound above.
    desktop.ws.send(JSON.stringify({ v: 2, type: "x".repeat(4_150_000) }));
    const rejected = await nextMessage(desktop.ws, "error");
    assert.equal(rejected.code, "unsupported_message_type",
      "an unknown desktop message type must still be refused");
    assert.equal(
      rejected.message,
      `unsupported desktop message type: ${"x".repeat(64)}`,
      "the echo must truncate the offending type at 64 characters",
    );
    assert.ok(
      Buffer.byteLength(JSON.stringify(rejected)) <= 4 * 1024 * 1024 - 64 * 1024,
      "the error frame must stay inside the desktop's inbound bound",
    );
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN,
      "the truncated error must not kill the desktop socket");
  } finally {
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("truncates the echoed type in the web arm of unsupported_message_type too", async () => {
  // Round-32 review: the web arm echoed the offending type in full while the
  // desktop arm truncated at 64, so PROTOCOL.md's unconditional 64-character
  // statement was only half true. A near-ingress-cap type from a web client
  // re-encodes to an error frame that can exceed the web socket's own
  // outbound high-water mark and terminate the offending (not the desktop)
  // socket; the symmetric truncation keeps the reply small and the doc true
  // for both directions.
  const isolated = await spawnRelay();
  const suffix = Date.now();
  const accessToken = `access-token-webecho-${suffix}-000001`;
  const desktopSecret = `desktop-secret-webecho-${suffix}-001`;
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(
      `endpoint_webecho_${suffix}`, accessToken, desktopSecret, isolated.wsUrl);
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(`endpoint_webecho_${suffix}`, accessToken, {}, isolated.wsUrl);
    await connected;

    web.ws.send(JSON.stringify({ v: 2, type: "x".repeat(300) }));
    const rejected = await nextMessage(web.ws, "error");
    assert.equal(rejected.code, "unsupported_message_type",
      "an unknown web message type must still be refused");
    assert.equal(
      rejected.message,
      `unsupported web message type: ${"x".repeat(64)}`,
      "the web arm must truncate the echoed type at 64 characters, like the desktop arm",
    );
    assert.equal(web.ws.readyState, web.ws.OPEN,
      "the truncated error must not kill the web socket");
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("answers desktop_offline before measuring an oversized frame", async () => {
  // Round-19 review: PROTOCOL.md promises "when the desktop disconnects, first
  // answer desktop_offline; the frame is neither measured nor forwarded" — no
  // test pinned this, and a refactor moving the measurement gate ahead of the
  // offline check kept the suite green (M5 mutation evidence). This test:
  // after the desktop terminate, the web sends an oversized frame and must
  // receive desktop_offline, not frame_too_large.
  const isolated = await spawnRelay();
  const endpointId = `endpoint_offlinegate_${Date.now()}`;
  const accessToken = "access-token-offlinegate-00000000000001";
  const desktopSecret = "desktop-secret-offlinegate-00000000001";
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl);
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    const offline = nextMessage(web.ws, "desktop_connection_state");
    desktop.ws.terminate();
    assert.equal((await offline).status, "offline",
      "the relay must observe the desktop loss before the oversized frame arrives");

    const pad = "x".repeat(4_150_000);
    web.ws.send(JSON.stringify({ v: 2, type: "rpc_request", request_id: "req-offline-big", command: "chat", args: { pad } }));
    const answered = await nextMessage(web.ws, "error");
    assert.equal(answered.code, "desktop_offline",
      "a disconnected desktop must be answered desktop_offline before any measurement");
    assert.equal(web.ws.readyState, web.ws.OPEN,
      "the offline answer must be informational; the web socket stays open");
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("forwards a legal desktop event inside the old role-blind false-positive window", async () => {
  // Round-16 review (M3): the desktop inbound bound only constrains
  // web→desktop. desktop→web events landing in the window "desktop bound −
  // envelope headroom < frame size ≤ the desktop's own outbound cap" were
  // previously misjudged as frame_too_large and silently dropped (the browser
  // has no bound; the forward would have succeeded); after the role narrowing
  // they must reach the web client as usual.
  const isolated = await spawnRelay();
  const endpointId = `endpoint_role_scope_${Date.now()}`;
  const accessToken = "access-token-role-scope-00000000000001";
  const desktopSecret = "desktop-secret-role-scope-000000000001";
  let desktop;
  let web;
  try {
    desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl);
    const connected = nextMessage(desktop.ws, "web_client_connected");
    web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    // A legal desktop event (≤ the desktop's own outbound cap of 4,128,768),
    // but once the forwarding envelope headroom is added it lands in the old
    // misjudgment window (> 4,128,768 − 512).
    const target = 4_128_543;
    const base = JSON.stringify({
      v: 2,
      type: "event",
      event: "chat:delta",
      stream_epoch: "epoch-big",
      seq: 1,
      payload: "",
    });
    const padLength = target - Buffer.byteLength(base);
    const frame = base.replace('"payload":""', `"payload":"${"x".repeat(padLength)}"`);
    assert.equal(Buffer.byteLength(frame), target);
    const eventPromise = nextMessage(web.ws, "event");
    desktop.ws.send(frame);

    const event = await eventPromise;
    assert.equal(event.payload.length, padLength,
      "the desktop event must reach the web client intact: the desktop bound \
       only governs web→desktop forwards, not this direction");
    await expectNoMessage(desktop.ws, "error");
    assert.equal(desktop.ws.readyState, desktop.ws.OPEN);
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);
  } finally {
    closeSocket(web?.ws);
    closeSocket(desktop?.ws);
    await stopRelay(isolated.child);
  }
});

test("survives a desktop frame the relay cannot serialize and lets a fresh web client rejoin with the rejoin flag", async () => {
  const isolated = await spawnRelay();
  const endpointId = `endpoint_deep_event_${Date.now()}`;
  const accessToken = "access-token-deep-event-00000000000001";
  const desktopSecret = "desktop-secret-deep-event-0000000000001";
  try {
    const desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl);
    const connected = nextMessage(desktop.ws, "web_client_connected");
    const web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    const disconnected = nextMessage(desktop.ws, "web_client_disconnected");
    const deepPayload = `${"[".repeat(20000)}0${"]".repeat(20000)}`;
    desktop.ws.send(`{"v":2,"type":"event","payload":${deepPayload}}`);

    // After #781 this frame class is rejected at ingress (bad_json, all
    // sockets stay open); older trees would forward the frame and it kills the
    // web socket. The two world lines reconverge here before the explicit
    // disconnect/rejoin — round-16 review M4: the earlier early-return made
    // the rejoin tail unreachable and the web_rejoining=true promised by the
    // test name was never driven; the tail must sit where it is reachable
    // before the early return.
    const ingressError = await nextMessageOrTimeout(desktop.ws, "error");
    if (ingressError) {
      assert.equal(ingressError.code, "bad_json");
      assert.equal(desktop.ws.readyState, desktop.ws.OPEN);
      assert.equal(web.ws.readyState, web.ws.OPEN);
      await expectStillOpen(web.ws);
    } else {
      // Tree without the ingress bound: the frame was forwarded and the bad
      // frame killed the web socket.
      await waitForClose(web.ws);
    }
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);

    closeSocket(web.ws);
    await disconnected;
    const rejoinNotice = nextMessage(desktop.ws, "web_client_connected");
    const rejoined = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    const rejoin = await rejoinNotice;
    assert.equal(rejoin.web_rejoining, true,
      "a fresh web client after a real disconnect must be flagged as a rejoin, \
       not a takeover — this is what the test name promises");
    assert.equal(rejoined.joined.desktop_connected, true);
    const event = nextMessage(rejoined.ws, "event");
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "event",
      payload: { marker: "after-deep" },
    }));
    assert.deepEqual((await event).payload, { marker: "after-deep" });
    assert.equal(isolated.child.exitCode, null);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("loads a state larger than today's default capacity and refuses only new revocations", async () => {
  // The upgrade shape of the same rule: an older relay could legitimately
  // persist more tombstones than today's derivation allows (65,536 at the
  // defaults; real tombstones are ~96-213 bytes, the old capacity 100,000).
  // The relay must start and keep every loaded tombstone enforced.
  const entries = Array.from({ length: 70_000 }, (_, i) => ({
    endpoint_id: `tomb_${String(i).padStart(8, "0")}_xxxx`,
    revoked_at: "2026-01-01T00:00:00.000Z",
  }));
  const statePath = join(testRoot, `state-over-capacity-${Date.now()}.json`);
  await writeFile(statePath, JSON.stringify({ version: 1, revoked_endpoints: entries }));
  const isolated = await spawnRelay({ PINVOU_REMOTE_STATE_PATH: statePath });
  try {
    assert.match(isolated.output(), /revoked_endpoints=70000/u);
    const health = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
    assert.equal(health.endpoint_count, 0);
    // A new revocation is refused by the write-side capacity with its own
    // code — not as a persistence failure — and the loaded file is untouched.
    const desktop = await registerDesktop(
      "endpoint_over_capacity_xxxx",
      "capacity-token-000000000000000000x",
      "capacity-secret-00000000000000000x",
      isolated.wsUrl,
    );
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: "endpoint_over_capacity_xxxx",
    }));
    const refusal = await nextMessage(desktop.ws, "error");
    assert.equal(refusal.code, "revoked_endpoint_capacity_reached");
    await waitForClose(desktop.ws);
    const persisted = JSON.parse(await readFile(statePath, "utf8"));
    assert.equal(persisted.revoked_endpoints.length, 70_000);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("survives illegal websocket frames at the receiver and keeps serving", async () => {
  const isolated = await spawnRelay();
  try {
    // The ws Receiver rejects frame-header violations — declared length over
    // maxPayload, reserved opcodes — before any JSON parsing or
    // authentication runs, and ws turns an unlistened 'error' event into
    // ERR_UNHANDLED_ERROR, killing the process. One pre-auth frame with no
    // Origin header must therefore terminate only the offending socket.

    // 1. Oversize declared length: masked binary frame announcing 8 MiB
    //    against the 4 MiB maxPayload; no payload bytes are needed.
    const oversize = await upgradeRaw(isolated.port);
    const oversizeFrame = Buffer.alloc(14);
    oversizeFrame[0] = 0x82; // FIN + binary opcode
    oversizeFrame[1] = 0x80; // masked, 7-bit length 0 -> 64-bit extended
    oversizeFrame.writeBigUInt64BE(8n * 1024n * 1024n, 2);
    crypto.randomBytes(4).copy(oversizeFrame, 10);
    const oversizeClosed = waitForRawClose(oversize);
    oversize.write(oversizeFrame);
    await oversizeClosed;

    // 2. Protocol violation: reserved opcode 3, six bytes, still pre-auth.
    const reserved = await upgradeRaw(isolated.port);
    const reservedFrame = Buffer.alloc(6);
    reservedFrame[0] = 0x83; // FIN + reserved opcode 3
    reservedFrame[1] = 0x80; // masked, zero length
    crypto.randomBytes(4).copy(reservedFrame, 2);
    const reservedClosed = waitForRawClose(reserved);
    reserved.write(reservedFrame);
    await reservedClosed;

    // The process survived both frames and still completes handshakes.
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);
    // Round-11: receiver-error terminations are loud — the healthz counter
    // lets an operator tell "client hung up" from "endpoint keeps sending
    // poisoned frames".
    const health = await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`);
    assert.equal(health.ok, true);
    const healthBody = await health.json();
    assert.equal(healthBody.receiver_error_terminations >= 2, true,
      `both poisoned frames must be counted, got ${JSON.stringify(healthBody)}`);
    const healthy = await openSocket(isolated.wsUrl);
    assert.equal(healthy.readyState, healthy.OPEN);
    closeSocket(healthy);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("survives a client RST between the upgrade request and the handshake and keeps serving", async () => {
  // Round-14 honesty correction of the round-12 wording: this is an
  // observation pin, not a pin for the repo's own upgrade-path guard.
  // Empirically the immediate RST always wins the race — the 'upgrade'
  // event never fires, Node's HTTP server swallows the raw-socket error,
  // and ws 8.x attaches its own `socket.on("error")` synchronously as the
  // first line of handleUpgrade — so deleting the repo guard at
  // server.js (socket.on("error")) keeps this test green by construction
  // (verified by mutation, 0/12 kills). What the test does pin is the
  // observable contract that matters operationally: a pre-auth RST packet
  // must never take the relay process down, and the relay must keep
  // serving fresh handshakes afterwards.
  const isolated = await spawnRelay();
  try {
    let stderr = "";
    const onStderr = (chunk) => { stderr += String(chunk); };
    isolated.child.stderr.on("data", onStderr);
    try {
      await new Promise((resolve, reject) => {
        const raw = netConnect(isolated.port, "127.0.0.1");
        const key = crypto.randomBytes(16).toString("base64");
        raw.setNoDelay(true);
        const timer = setTimeout(() => {
          raw.destroy();
          reject(new Error("the relay neither completed nor tore down the aborted upgrade within 3000ms"));
        }, 3000);
        raw.on("close", () => { clearTimeout(timer); resolve(); });
        raw.on("error", () => { /* RST: expected */ });
        raw.on("connect", () => {
          // Same well-formed request as upgradeRaw (no Origin header: the
          // handshake passes pre-auth), then an immediate RST so the reset
          // races the server-side upgrade processing.
          raw.write(
            `GET /pinvou3/remote/ws HTTP/1.1\r\n`
            + `Host: 127.0.0.1:${isolated.port}\r\n`
            + `Upgrade: websocket\r\n`
            + `Connection: Upgrade\r\n`
            + `Sec-WebSocket-Key: ${key}\r\n`
            + `Sec-WebSocket-Version: 13\r\n\r\n`,
          );
          if (typeof raw.resetAndDestroy === "function") raw.resetAndDestroy();
          else raw.destroy();
        });
      });
    } finally {
      // Detach even on the rejection path so a failed probe cannot leak the
      // listener onto the shared child's stderr stream.
      isolated.child.stderr.off("data", onStderr);
    }

    // The process survived the aborted handshake and its stderr shows no
    // unhandled-error crash.
    assert.equal(isolated.child.exitCode, null);
    assert.equal(isolated.child.signalCode, null);
    assert.doesNotMatch(stderr, /unhandled[\s_'-]*error/i);

    // The relay still answers probes and completes fresh handshakes.
    const health = await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`);
    assert.equal(health.ok, true);
    const healthy = await openSocket(isolated.wsUrl);
    assert.equal(healthy.readyState, healthy.OPEN);
    closeSocket(healthy);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("a newer desktop registration replaces the old socket and keeps the web lease", async (t) => {
  const endpointId = `endpoint_desktop_replace_${Date.now()}`;
  const accessToken = "access-token-desktop-replace-000000001";
  const desktopSecret = "desktop-secret-desktop-replace-00000001";
  const first = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(first.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;
  const replacedNotice = nextMessage(first.ws, "desktop_endpoint_replaced");
  const replacedClose = waitForCloseInfo(first.ws);
  const second = await registerDesktop(endpointId, accessToken, desktopSecret);
  t.after(() => { closeSocket(web.ws); closeSocket(second.ws); });

  assert.deepEqual(await replacedNotice, {
    v: 2,
    type: "desktop_endpoint_replaced",
    endpoint_id: endpointId,
  });
  assert.equal(second.registered.web_client_connected, true);
  assert.equal(second.registered.lease_id, web.joined.lease_id);
  assert.deepEqual(await replacedClose, { code: 4001, reason: "desktop endpoint replaced" });

  // NOTE(no deterministic late-frame pin): the relay closes the replaced
  // socket with 4001 before any deterministic send can land in the CLOSING
  // window — a client-side send here is dropped locally by the ws client and
  // would pass even with the server-side `endpoint.desktop !== ws` guard
  // deleted. The observable contract (replaced notice, 4001 close, untouched
  // lease round-trip below) is the deterministic part; the replacement guard
  // itself remains defense-in-depth for the replacement race.

  // The untouched lease still round-trips through the replacement desktop.
  const forwarded = nextMessage(second.ws, "rpc_request");
  web.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    id: "after-replace",
    client_request_id: "after-replace",
    command: "list_sessions",
    args: {},
  }));
  const received = await forwarded;
  assert.equal(received.lease_id, web.joined.lease_id);
  assert.equal(received.id, "after-replace");
});

// Round-11 review: `web_rejoining` is relay-authoritative (set only on the
// relay-generated informational frames). A token-holding web client must not
// be able to smuggle the field through a forwarded frame where it is
// indistinguishable from a relay-set field at the type level — the desktop
// honors it only on those relay-generated frames, and this keeps it that way.
test("client-supplied web_rejoining does not survive forwarding", async (t) => {
  const endpointId = `endpoint_rejoin_strip_${Date.now()}`;
  const accessToken = "access-token-rejoin-strip-000000001";
  const desktopSecret = "desktop-secret-rejoin-strip-00000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;
  t.after(() => { closeSocket(web.ws); closeSocket(desktop.ws); });

  const forwarded = nextMessage(desktop.ws, "rpc_request");
  web.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    id: "rejoin-smuggle",
    client_request_id: "rejoin-smuggle",
    command: "list_sessions",
    args: {},
    web_rejoining: true,
  }));
  const received = await forwarded;
  assert.equal("web_rejoining" in received, false,
    `a client-supplied web_rejoining must be stripped, got ${JSON.stringify(received)}`);
  assert.equal(received.id, "rejoin-smuggle");
});

test("a web client keeps its lease while the desktop is offline and loses it on takeover", async (t) => {
  const endpointId = `endpoint_offline_lease_${Date.now()}`;
  const accessToken = "access-token-offline-lease-000000001";
  const desktopSecret = "desktop-secret-offline-lease-00000001";
  let secondDesktop;
  let second;
  t.after(() => {
    closeSocket(web.ws);
    closeSocket(secondDesktop?.ws);
    closeSocket(second?.ws);
  });
  const firstDesktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(firstDesktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;

  const offline = nextMessage(web.ws, "desktop_connection_state");
  firstDesktop.ws.terminate();
  assert.equal((await offline).status, "offline");

  const offlineError = nextMessage(web.ws, "error");
  web.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    id: "while-away",
    client_request_id: "while-away",
    command: "list_sessions",
    args: {},
  }));
  assert.equal((await offlineError).code, "desktop_offline");
  assert.equal(web.ws.readyState, web.ws.OPEN);

  secondDesktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  assert.equal(secondDesktop.registered.lease_id, web.joined.lease_id);

  const forwarded = nextMessage(secondDesktop.ws, "rpc_request");
  web.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    id: "after-return",
    client_request_id: "after-return",
    command: "list_sessions",
    args: {},
  }));
  assert.equal((await forwarded).lease_id, web.joined.lease_id);
  const response = nextMessage(web.ws, "rpc_response");
  secondDesktop.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_response",
    id: "after-return",
    ok: true,
  }));
  assert.equal((await response).id, "after-return");

  // A takeover replaces the lease holder and closes it with 4001; its late
  // frames must not reach the desktop as if they were still active traffic.
  const replaced = nextMessage(web.ws, "endpoint_replaced");
  const replacedClose = waitForCloseInfo(web.ws);
  second = await joinWeb(endpointId, accessToken);
  assert.equal((await replaced).lease_id, web.joined.lease_id);
  assert.deepEqual(await replacedClose, { code: 4001, reason: "endpoint replaced" });

  // NOTE(no deterministic late-frame pin): same as the desktop-replacement
  // test — the takeover closes the replaced web socket before a deterministic
  // send can land, so a client-side send would pass even without the
  // server-side stale-lease/replacement guards. The deterministic contract is
  // the 4001 close plus the replacement lease round-trip below.

  // The replacement lease still round-trips.
  const forwardedAgain = nextMessage(secondDesktop.ws, "rpc_request");
  second.ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    id: "from-replacement",
    client_request_id: "from-replacement",
    command: "list_sessions",
    args: {},
  }));
  assert.equal((await forwardedAgain).lease_id, second.joined.lease_id);
});

test("reports recoverable framing errors without closing the socket", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));

  const binary = nextMessage(ws, "error");
  ws.send(Buffer.from("not-json-bytes"));
  assert.equal((await binary).code, "binary_unsupported");

  const badJson = nextMessage(ws, "error");
  ws.send("not json{");
  assert.equal((await badJson).code, "bad_json");

  const numberFrame = nextMessage(ws, "error");
  ws.send("42");
  assert.equal((await numberFrame).code, "bad_message");

  const arrayFrame = nextMessage(ws, "error");
  ws.send("[1,2]");
  assert.equal((await arrayFrame).code, "bad_message");

  // Every framing error above was informational: the same socket still
  // authenticates as a desktop afterwards.
  const endpointId = `endpoint_framing_${Date.now()}`;
  const registered = nextMessage(ws, "desktop_endpoint_registered");
  ws.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: endpointId,
    access_token: "access-token-framing-000000000000001",
    desktop_secret: "desktop-secret-framing-0000000000001",
  }));
  assert.equal((await registered).endpoint_id, endpointId);
  assert.equal(ws.readyState, ws.OPEN);
});

test("closes a socket that forwards before authenticating", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));
  const unauthorized = nextMessage(ws, "error");
  const closed = waitForCloseInfo(ws);
  ws.send(JSON.stringify({
    v: 2,
    type: "rpc_request",
    id: "pre-auth",
    client_request_id: "pre-auth",
    command: "list_sessions",
    args: {},
  }));
  assert.equal((await unauthorized).code, "authentication_required");
  assert.deepEqual(await closed, { code: 1008, reason: "authenticate first" });
});

test("rejects a concurrent revoke while the first is still being persisted", async () => {
  // A large tombstone state keeps the first revoke's persistence busy long
  // enough for the second revoke to land inside the in-progress window.
  const statePath = join(testRoot, `revoke-window-${Date.now()}.json`);
  const tombstones = [];
  for (let i = 0; i < 50000; i++) {
    tombstones.push(`{"endpoint_id":"endpoint_tombstone_${i}","revoked_at":"2026-01-01T00:00:00.000Z"}`);
  }
  await writeFile(statePath, `{"version":1,"revoked_endpoints":[${tombstones.join(",")}]}\n`);
  const isolated = await spawnRelay({ PINVOU_REMOTE_STATE_PATH: statePath });
  const endpointId = `endpoint_double_revoke_${Date.now()}`;
  const accessToken = "access-token-double-revoke-00000001";
  const desktopSecret = "desktop-secret-double-revoke-0000001";
  try {
    const desktop = await registerDesktop(endpointId, accessToken, desktopSecret, isolated.wsUrl);
    const connected = nextMessage(desktop.ws, "web_client_connected");
    const web = await joinWeb(endpointId, accessToken, {}, isolated.wsUrl);
    await connected;

    const revokedAck = nextMessage(desktop.ws, "desktop_endpoint_revoked", 10000);
    const inProgress = nextMessage(web.ws, "error", 10000);
    const inProgressClose = waitForCloseInfo(web.ws, 10000);
    desktop.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: endpointId,
      reason: "first",
    }));
    // Let the relay begin persisting the first revoke before racing it:
    // a macrotask hop lets the first frame enter relayStateMutation (the
    // in-persistence flag is set synchronously on arrival), so the race is
    // deterministic instead of trusting a wall-clock sleep to lose.
    await new Promise((resolve) => setTimeout(resolve, 0));
    web.ws.send(JSON.stringify({
      v: 2,
      type: "desktop_endpoint_revoke",
      endpoint_id: endpointId,
      desktop_secret: desktopSecret,
      reason: "second",
    }));

    assert.equal((await inProgress).code, "revocation_in_progress");
    assert.deepEqual(
      await inProgressClose,
      { code: 1008, reason: "endpoint revocation is already in progress" },
    );
    assert.equal((await revokedAck).reason, "first");
    await waitForClose(desktop.ws);

    const persistedState = JSON.parse(await readFile(statePath, "utf8"));
    assert.ok(persistedState.revoked_endpoints.some((entry) => entry.endpoint_id === endpointId));
  } finally {
    await stopRelay(isolated.child);
  }
});

test("a fifo at the state path fails startup instead of blocking the read", async (t) => {
  if (process.platform === "win32") {
    t.skip("Windows has no mkfifo");
    return;
  }
  // The regular-file check must precede readFile(): a FIFO at the state path
  // would otherwise block startup forever with no diagnostic and no signal
  // handlers registered yet.
  const fifoPath = join(testRoot, `relay-state-fifo-${Date.now()}`);
  await new Promise((resolve, reject) => {
    execFile("mkfifo", [fifoPath], (error) => (error ? reject(error) : resolve()));
  });
  const isolated = await spawnRelay(
    { PINVOU_REMOTE_STATE_PATH: fifoPath },
    { awaitListening: false },
  );
  try {
    await waitForExit(isolated.child, 10000);
    assert.notEqual(isolated.child.exitCode, 0);
    assert.equal(
      isolated.errors().trim(),
      "[relay-error] relay state path is not a regular file",
    );
  } finally {
    await stopRelay(isolated.child);
  }
});

test("accepts frames nested exactly to the wire depth cap", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));
  const error = nextMessage(ws, "error");
  // Well inside the cap, with a scalar at the bottom. It must clear the wire
  // guard and reach the protocol layer, which rejects it only for lacking
  // authentication.
  ws.send(`{"v":2,"payload":${"[".repeat(127)}0${"]".repeat(127)}}`);
  assert.equal((await error).code, "authentication_required");
  // The cap counts enclosing containers, so a container as the deepest value
  // is accepted one level deeper than a scalar would be. A fresh socket: the
  // first rejection already closed this one.
  const ws2 = await openSocket();
  t.after(() => closeSocket(ws2));
  const inner = nextMessage(ws2, "error");
  ws2.send(`{"v":2,"payload":${"[".repeat(128)}${"]".repeat(128)}}`);
  assert.equal((await inner).code, "authentication_required");
});

test("scans strings with escaped quotes and backslashes without false rejects", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));
  const error = nextMessage(ws, "error");
  // Backslash parity in the scanner's string skipping: escapes inside string
  // values must scan as plain string content and reach the protocol layer,
  // never a false duplicate-key or malformed verdict. The "tail\\" element
  // puts an even run of backslashes immediately before the closing quote —
  // the shape an any-backslash-means-escaped misreading terminates wrongly.
  ws.send('{"v":2,"payload":["say \\"hi\\"", "a\\\\b", "\u0076", "tail\\\\"]}');
  assert.equal((await error).code, "authentication_required");
});

test("scans a many-key frame in bounded time", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));
  // The scanner's escape probe must stay bounded by the key text. An
  // unbounded search to the end of the document made every key pay a scan of
  // the whole remaining frame, so one unauthenticated many-key frame stalled
  // the event loop for seconds; this frame scans in milliseconds when
  // bounded and for many seconds when not.
  const parts = new Array(220000);
  for (let i = 0; i < parts.length; i += 1) parts[i] = `"k${String(i).padStart(9, "0")}":1`;
  const reply = nextMessage(ws, "error", 5000);
  const started = performance.now();
  ws.send(`{${parts.join(",")}}`);
  assert.equal((await reply).code, "unsupported_protocol_version");
  assert(performance.now() - started < 2000, `scan took ${performance.now() - started} ms`);
  // The same shape with an escape-bearing key on every line: a large
  // escape-heavy frame must neither false-reject nor stall past the reply
  // timeout. A per-key-decode regression of this frame size costs tens of
  // milliseconds — inside timing noise for any bound loose enough for CI —
  // so the fixed-comparison property is enforced by construction (only the
  // two raw spellings compare equal) and by the escaped duplicate-key and
  // lookalike pins, not by a clock here. A fresh socket, since the plain
  // frame's unsupported_protocol_version closes this one.
  const ws2 = await openSocket();
  t.after(() => closeSocket(ws2));
  const escaped = new Array(120000);
  for (let i = 0; i < escaped.length; i += 1) escaped[i] = `"\\u006b${String(i).padStart(8, "0")}":1`;
  const escapedReply = nextMessage(ws2, "error", 5000);
  ws2.send(`{${escaped.join(",")}}`);
  assert.equal((await escapedReply).code, "unsupported_protocol_version");
});

test("a blank trusted proxy list is empty while an unset one inherits the allowlist", async () => {
  const spawnWithPeerBucketFull = async (env) => {
    const isolated = await spawnRelay({
      WS_CONNECT_LIMIT: "2",
      WS_CONNECT_WINDOW_MS: "60000",
      PINVOU_REMOTE_ALLOWED_PROXY_IPS: "127.0.0.1",
      ...env,
    });
    const sockets = [];
    try {
      sockets.push(await openSocket(isolated.wsUrl));
      sockets.push(await openSocket(isolated.wsUrl));
      return { isolated, sockets };
    } catch (error) {
      sockets.forEach(closeSocket);
      await stopRelay(isolated.child);
      throw error;
    }
  };
  // With the loopback peer's bucket full, a forwarded address opens a fresh
  // bucket only if the peer is a trusted proxy.
  const forwarded = { headers: { "x-forwarded-for": "198.51.100.7" } };
  const inherited = await spawnWithPeerBucketFull({});
  try {
    const own = await openSocket(inherited.isolated.wsUrl, forwarded);
    closeSocket(own);
  } finally {
    inherited.sockets.forEach(closeSocket);
    await stopRelay(inherited.isolated.child);
  }
  for (const value of ["", "   "]) {
    const blank = await spawnWithPeerBucketFull({ PINVOU_REMOTE_TRUSTED_PROXY_IPS: value });
    try {
      assert.equal(await rejectedUpgrade(blank.isolated.wsUrl, forwarded), 429);
    } finally {
      blank.sockets.forEach(closeSocket);
      await stopRelay(blank.isolated.child);
    }
  }
});

test("serves 503 instead of crashing when a web asset becomes unreadable", async (t) => {
  if (process.platform === "win32") {
    t.skip("file modes do not restrict read access on Windows");
    return;
  }
  if (process.getuid?.() === 0) {
    t.skip("file modes do not restrict root");
    return;
  }
  const unreadableWebDir = join(testRoot, `web-unreadable-${Date.now()}`);
  await mkdir(unreadableWebDir, { recursive: true });
  const indexPath = join(unreadableWebDir, "index.html");
  await writeFile(indexPath, "<html></html>");
  await chmod(indexPath, 0o000);
  const isolated = await spawnRelay({ PINVOU_REMOTE_WEB_DIR: unreadableWebDir });
  try {
    // stat() still succeeds on a mode-000 file, so only the read fails: the
    // same shape as a redeploy replacing files under a request.
    const response = await fetch(`${isolated.httpUrl}/pinvou3/remote/`);
    assert.equal(response.status, 503);
    assert.equal(await response.text(), "WebUI build is not available");
    // HEAD reads too, so its status can never disagree with the GET.
    const head = await fetch(`${isolated.httpUrl}/pinvou3/remote/`, { method: "HEAD" });
    assert.equal(head.status, 503);
    const follower = await openSocket(isolated.wsUrl);
    closeSocket(follower);
    assert.equal(isolated.child.exitCode, null);
  } finally {
    await chmod(indexPath, 0o600).catch(() => {});
    await stopRelay(isolated.child);
  }
});

test("serves 503 for the site root when the web build is missing entirely", async () => {
  const emptyWebDir = join(testRoot, `web-empty-${Date.now()}`);
  await mkdir(emptyWebDir, { recursive: true });
  const isolated = await spawnRelay({ PINVOU_REMOTE_WEB_DIR: emptyWebDir });
  try {
    // The site entry is the build: a missing index.html is "build is not
    // available" (503), not an ordinary 404. A missing asset with an
    // extension stays a plain 404 (a stale reference to a replaced build),
    // and an extensionless SPA route falls back to the same missing entry.
    const root = await fetch(`${isolated.httpUrl}/pinvou3/remote/`);
    assert.equal(root.status, 503);
    assert.equal(await root.text(), "WebUI build is not available");
    // HEAD reads the same site entry, so an uptime probe cannot disagree
    // with the GET that follows it.
    const rootHead = await fetch(`${isolated.httpUrl}/pinvou3/remote/`, { method: "HEAD" });
    assert.equal(rootHead.status, 503);
    assert.equal(
      (await fetch(`${isolated.httpUrl}/pinvou3/remote/staleAsset-12345678.js`)).status,
      404,
    );
    assert.equal(
      (await fetch(`${isolated.httpUrl}/pinvou3/remote/some/route`)).status,
      503,
    );
  } finally {
    await stopRelay(isolated.child);
  }
});

test("matches expanded and mapped ip spellings canonically", async () => {
  // The trust entry is spelled in fully expanded form; the loopback peer
  // reports ::1. Trust must hold so the forwarded connection opens a private
  // bucket, and the plain connection must then consume the peer bucket.
  const isolated = await spawnRelay({
    PINVOU_REMOTE_HOST: "::",
    WS_CONNECT_LIMIT: "1",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "0:0:0:0:0:0:0:1",
  });
  const loopbackUrl = `ws://[::1]:${isolated.port}/pinvou3/remote/ws`;
  let first;
  let second;
  try {
    first = await openSocket(loopbackUrl, { headers: { "x-forwarded-for": "198.51.100.9" } });
    assert.equal(await rejectedUpgrade(loopbackUrl, {
      headers: { "x-forwarded-for": "198.51.100.9" },
    }), 429);
    second = await openSocket(loopbackUrl);
  } finally {
    closeSocket(first);
    closeSocket(second);
    await stopRelay(isolated.child);
  }
});

test("a mapped dotted-tail trust entry matches its reduced address", async () => {
  // The dotted quad is the literal tail here, so the guard that rejects
  // "1.2.3.4::" must keep accepting "::ffff:127.0.0.1": the entry reduces to
  // the plain IPv4 the peer reports and trust must survive that reduction.
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "1",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "::ffff:127.0.0.1",
  });
  let first;
  try {
    first = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "198.51.100.10" } });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "198.51.100.10" },
    }), 429);
    // The plain connection uses the unattributed peer bucket, so its success
    // proves the XFF bucket — not the peer bucket — was consumed, i.e. the
    // peer really was trusted through the mapped spelling.
    const plain = await openSocket(isolated.wsUrl);
    closeSocket(plain);
  } finally {
    closeSocket(first);
    await stopRelay(isolated.child);
  }
});

test("loopback peers stay admitted under a non-loopback allowlist", async () => {
  // PROTOCOL.md promises that a direct peer on 127.0.0.1 or ::1 is always
  // admitted, whatever the allowlist says. The promise is only observable
  // when the allowlist is non-empty and excludes loopback, and it is exactly
  // there that a literal-compare loopback check dies for ::1: the peer is
  // canonicalized to the expanded eight-group form before the check.
  const isolated = await spawnRelay({
    PINVOU_REMOTE_HOST: "::",
    PINVOU_REMOTE_ALLOWED_PROXY_IPS: "192.0.2.1",
    PINVOU_REMOTE_STATE_PATH: join(testRoot, `loopback-admit-${Date.now()}.json`),
  });
  try {
    for (const host of ["127.0.0.1", "[::1]"]) {
      const response = await fetch(`http://${host}:${isolated.port}/pinvou3/remote/healthz`);
      assert.equal(response.status, 200, `loopback peer ${host} was rejected`);
      await response.text();
    }
  } finally {
    await stopRelay(isolated.child);
  }
});

test("a forwarded ipv6 item shares its canonical bucket", async () => {
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "1",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "127.0.0.1",
  });
  let first;
  try {
    first = await openSocket(isolated.wsUrl, { headers: { "x-forwarded-for": "2001:db8::1" } });
    // The fully expanded, uppercase spelling of the same address must land in
    // the one bucket instead of opening a fresh one.
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "2001:0DB8:0000:0000:0000:0000:0000:0001" },
    }), 429);
  } finally {
    closeSocket(first);
    await stopRelay(isolated.child);
  }
});

test("zone id entries start on every supported runtime", async () => {
  // The zone suffix is split off and validated here, so acceptance no longer
  // depends on the runtime's own zone-id support.
  const isolated = await spawnRelay({
    PINVOU_REMOTE_ALLOWED_PROXY_IPS: "FE80::1%wlp9s0",
  });
  try {
    const health = await (await fetch(`${isolated.httpUrl}/pinvou3/remote/healthz`)).json();
    assert.equal(health.endpoint_count, 0);
  } finally {
    await stopRelay(isolated.child);
  }
});

test("rejects path traversal outside the web root", async () => {
  // safeWebPath is the file-read boundary: decode the route, then confine the
  // result to the web root. Every shape below would escape it (or smuggle a
  // null byte or a Windows drive prefix) and must be refused as a bad path,
  // never served — the bait file sits one level above the web root, exactly
  // where the decoded ".." points.
  const bait = join(testRoot, "traversal-bait.txt");
  await writeFile(bait, "outside the web root");
  const rejected = [
    "/pinvou3/remote/..%2ftraversal-bait.txt",
    "/pinvou3/remote/assets%2f..%2f..%2ftraversal-bait.txt",
    "/pinvou3/remote/%00index.html",
    "/pinvou3/remote/C:%2ftraversal-bait.txt",
  ];
  try {
    for (const route of rejected) {
      const response = await fetch(`${httpUrl}${route}`);
      assert.equal(response.status, 400, route);
      assert.equal(await response.text(), "bad path", route);
    }
    assert.equal((await fetch(`${httpUrl}/pinvou3/remote/app.js`)).status, 200);
  } finally {
    await rm(bait, { force: true });
  }
});

test("consults X-Real-IP only when X-Forwarded-For is entirely absent", async () => {
  const isolated = await spawnRelay({
    WS_CONNECT_LIMIT: "1",
    WS_CONNECT_WINDOW_MS: "60000",
    PINVOU_REMOTE_TRUSTED_PROXY_IPS: "127.0.0.1",
  });
  let realIp;
  let peer;
  try {
    // With no forwarded header at all, X-Real-IP chooses the bucket.
    realIp = await openSocket(isolated.wsUrl, { headers: { "x-real-ip": "198.51.100.7" } });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-real-ip": "198.51.100.7" },
    }), 429);
    // A present-but-unusable forwarded header outranks X-Real-IP: the
    // connection falls back to the peer bucket, and a second connection with
    // the same unusable header must not open a bucket for its X-Real-IP.
    peer = await openSocket(isolated.wsUrl, {
      headers: { "x-forwarded-for": "not-an-ip", "x-real-ip": "203.0.113.9" },
    });
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: { "x-forwarded-for": "", "x-real-ip": "203.0.113.9" },
    }), 429);
    assert.equal(await rejectedUpgrade(isolated.wsUrl), 429);
    // Unusable by size is the same rule: a header past the forwarded-header
    // cap must fall back to the peer (whose bucket is full) even though an
    // attacker-chosen X-Real-IP names a fresh bucket...
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: {
        "x-forwarded-for": `1.2.3.4, ${"x".repeat(4200)}`,
        "x-real-ip": "203.0.113.8",
      },
    }), 429);
    // ...and so must an at-cap header whose final item is junk: only the
    // entirely-absent case may consult X-Real-IP at all.
    assert.equal(await rejectedUpgrade(isolated.wsUrl, {
      headers: {
        "x-forwarded-for": `1.2.3.4, ${"x".repeat(4087)}`,
        "x-real-ip": "203.0.113.10",
      },
    }), 429);
  } finally {
    closeSocket(realIp);
    closeSocket(peer);
    await stopRelay(isolated.child);
  }
});

test("state validation failures name their own reason", async () => {
  const cases = [
    ["definitely not json", "relay_state_load_failed: invalid JSON"],
    [`{"version":1,"revoked_endpoints":[{"endpoint_id":"ab","revoked_at":"2026-01-01T00:00:00.000Z"}]}`,
      "relay_state_load_failed: malformed revoked endpoint"],
    [`{"version":1,"revoked_endpoints":"not-an-array"}`,
      "relay_state_load_failed: unsupported or malformed state"],
  ];
  for (const [contents, message] of cases) {
    const statePath = join(testRoot, `state-shape-${Date.now()}-${Math.random().toString(16).slice(2)}.json`);
    await writeFile(statePath, contents);
    await expectStartupFailure(
      { PINVOU_REMOTE_STATE_PATH: statePath },
      `[relay-error] ${message}`,
    );
  }
});

test("relay state exceeding the configured maximum names the limit", async () => {
  const statePath = join(testRoot, `oversize-state-${Date.now()}.json`);
  await writeFile(statePath, "0".repeat(2048));
  await expectStartupFailure(
    { PINVOU_REMOTE_STATE_PATH: statePath, MAX_RELAY_STATE_BYTES: "1024" },
    "[relay-error] relay state exceeds MAX_RELAY_STATE_BYTES",
  );
});

test("a failed bind reports a fixed error without the bind address", async () => {
  const first = await spawnRelay({});
  try {
    const second = await spawnRelay({ PORT: String(first.port) }, { awaitListening: false });
    try {
      await waitForExit(second.child, 10000);
      assert.notEqual(second.child.exitCode, 0);
      assert.equal(second.errors().trim(), "[relay-error] listen_failed code=EADDRINUSE");
      assert.ok(!second.errors().includes(String(first.port)), "bind address echoed into stderr");
    } finally {
      await stopRelay(second.child);
    }
  } finally {
    await stopRelay(first.child);
  }
});

test("rejects frames nested beyond the wire depth cap as bad_json", async (t) => {
  const ws = await openSocket();
  t.after(() => closeSocket(ws));
  const error = nextMessage(ws, "error");
  // The wire guard caps nesting at 128 levels. JSON.parse alone would accept
  // this frame and fail later with a less specific rejection.
  ws.send(`{"payload":${"[".repeat(200)}${"]".repeat(200)}}`);
  assert.equal((await error).code, "bad_json");
  // One container past the scalar boundary in the accepts test.
  const inner = nextMessage(ws, "error");
  ws.send(`{"v":2,"payload":${"[".repeat(129)}${"]".repeat(129)}}`);
  assert.equal((await inner).code, "bad_json");
});

test("notifies the desktop when the active web client disconnects", async (t) => {
  const endpointId = `endpoint_disconnect_notice_${Date.now()}`;
  const accessToken = "access-token-disconnect-notice-000001";
  const desktopSecret = "desktop-secret-disconnect-notice-0001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const connected = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  await connected;
  t.after(() => closeSocket(desktop.ws));

  const disconnected = nextMessage(desktop.ws, "web_client_disconnected");
  closeSocket(web.ws);
  assert.deepEqual(await disconnected, {
    v: 2,
    type: "web_client_disconnected",
    endpoint_id: endpointId,
    lease_id: web.joined.lease_id,
  });
});

test("rejects a hostile Host header without killing the relay", async () => {
  // An out-of-range port in Host makes the URL constructor throw; the relay
  // must answer 400 and keep serving, not die on an unhandled rejection.
  const poisoned = await new Promise((resolve, reject) => {
    const req = httpRequest(
      { host: "127.0.0.1", port, path: "/pinvou3/remote/healthz", headers: { host: "h:99999999" } },
      (res) => {
        res.resume();
        res.on("end", () => resolve(res.statusCode));
      },
    );
    req.on("error", reject);
    req.end();
  });
  assert.equal(poisoned, 400);
  // The process survived and still answers a well-formed probe.
  const healthy = await new Promise((resolve, reject) => {
    const req = httpRequest(`${httpUrl}/pinvou3/remote/healthz`, (res) => {
      res.resume();
      res.on("end", () => resolve(res.statusCode));
    });
    req.on("error", reject);
    req.end();
  });
  assert.equal(healthy, 200);
});

test("destroys an upgrade request with a hostile Host header without killing the relay", async () => {
  // Same poison over the upgrade path: the sync listener must not turn the
  // throw into an uncaught exception.
  await new Promise((resolve, reject) => {
    const raw = netConnect(port, "127.0.0.1");
    // The reject path answers with the fixed 400 banner before destroying the
    // socket. This client never reads that banner, so it must put the socket
    // into flowing mode: a paused socket withholds 'close' behind the unread
    // bytes, and the strict deadline below would measure our own stall
    // instead of the relay's teardown.
    raw.resume();
    // Strict teardown expectation: only the relay closing/destroying the
    // hostile socket resolves. If the socket is still alive after 1500ms the
    // relay accepted the request and stalled it, which must fail the test.
    const timer = setTimeout(() => {
      raw.destroy();
      reject(new Error("the relay neither closed nor destroyed the hostile upgrade socket within 1500ms"));
    }, 1500);
    raw.on("close", () => { clearTimeout(timer); resolve(); });
    raw.on("error", () => { /* destroyed by the relay: expected */ });
    raw.write(
      "GET /pinvou3/remote/ws HTTP/1.1\r\n" +
      "Host: h:99999999\r\n" +
      "Upgrade: websocket\r\n" +
      "Connection: Upgrade\r\n" +
      // No Sec-WebSocket-Key: the hostile-Host guard fires before the
      // handshake is validated, and a credential-shaped probe value would
      // trip the secret scanner.
      "Sec-WebSocket-Version: 13\r\n\r\n",
    );
  });
  assert.equal(relay.exitCode, null);
  assert.equal(relay.signalCode, null);
  // A well-formed WebSocket connection still completes afterwards.
  const ws = await openSocket();
  assert.equal(ws.readyState, ws.OPEN);
  closeSocket(ws);
});

test("marks a rejoin after the web socket died, but not a takeover", async (t) => {
  const endpointId = `endpoint_rejoin_flag_${Date.now()}`;
  const accessToken = "access-token-rejoin-flag-00000001";
  const desktopSecret = "desktop-secret-rejoin-flag-000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const firstJoin = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  const first = await firstJoin;
  assert.equal(first.web_rejoining, false);
  t.after(() => closeSocket(desktop.ws));

  // Watchdog-style recovery: the previous socket dies, then the same token
  // holder rejoins. The desktop must see web_rejoining=true so it can keep
  // lease-scoped state instead of wiping it.
  const disconnected = nextMessage(desktop.ws, "web_client_disconnected");
  closeSocket(web.ws);
  await disconnected;
  const rejoinNotice = nextMessage(desktop.ws, "web_client_connected");
  const rejoined = await joinWeb(endpointId, accessToken);
  const rejoin = await rejoinNotice;
  assert.equal(rejoin.web_rejoining, true);
  assert.notEqual(rejoin.lease_id, first.lease_id);

  // A join that replaces a live client is a takeover, not a rejoin.
  const takeoverNotice = nextMessage(desktop.ws, "web_client_connected");
  const second = await joinWeb(endpointId, accessToken);
  const takeover = await takeoverNotice;
  assert.equal(takeover.web_rejoining, false);
  assert.notEqual(takeover.lease_id, rejoin.lease_id);

  // One more death-and-rejoin cycle: the flag must be recomputed to true
  // again (the takeover reset it, the fresh rejoin sets it back).
  const disconnectSecond = nextMessage(desktop.ws, "web_client_disconnected");
  closeSocket(second.ws);
  await disconnectSecond;
  const reRejoinNotice = nextMessage(desktop.ws, "web_client_connected");
  const third = await joinWeb(endpointId, accessToken);
  const reRejoin = await reRejoinNotice;
  assert.equal(reRejoin.web_rejoining, true);

  // After a REJOIN (not a takeover) dies, a desktop re-registration must
  // see the consistent no-web state (web_client_connected:false AND
  // web_rejoining:false) — the rejoin flag describes the incumbent web
  // session and dies with it; a stale true here would read as phantom
  // lease state to preserve. This is exactly the sequence the takeover
  // tail above cannot catch: only a death right after a rejoin leaves the
  // stale true behind without the close-path reset.
  const disconnectThird = nextMessage(desktop.ws, "web_client_disconnected");
  closeSocket(third.ws);
  await disconnectThird;
  closeSocket(desktop.ws);
  const reregistered = await registerDesktop(endpointId, accessToken, desktopSecret);
  t.after(() => closeSocket(reregistered.ws));
  assert.equal(reregistered.registered.web_client_connected, false);
  assert.equal(reregistered.registered.web_rejoining, false);
});

test("forwards the incumbent rejoin flag on desktop re-registration", async (t) => {
  const endpointId = `endpoint_rejoin_fwd_${Date.now()}`;
  const accessToken = "access-token-rejoin-fwd-00000001";
  const desktopSecret = "desktop-secret-rejoin-fwd-000001";
  const desktop = await registerDesktop(endpointId, accessToken, desktopSecret);
  const firstJoin = nextMessage(desktop.ws, "web_client_connected");
  const web = await joinWeb(endpointId, accessToken);
  const first = await firstJoin;
  assert.equal(first.web_rejoining, false);
  t.after(() => closeSocket(desktop.ws));

  // Web dies then rejoins: the incumbent (the rejoined socket) is flagged.
  const disconnected = nextMessage(desktop.ws, "web_client_disconnected");
  closeSocket(web.ws);
  await disconnected;
  const rejoinNotice = nextMessage(desktop.ws, "web_client_connected");
  const rejoined = await joinWeb(endpointId, accessToken);
  const rejoin = await rejoinNotice;
  assert.equal(rejoin.web_rejoining, true);

  // The desktop reconnects (relay restart / socket drop) while the rejoined
  // web client is still online: the fresh registration must forward the
  // incumbent's web_rejoining=true so the desktop keeps its lease-scoped
  // state instead of wiping it. Without the passthrough the flag would
  // default to false and the lease-churn bug (staged state wiped on every
  // desktop reconnect) would return on exactly this path.
  //
  // The re-registration path ALSO notifies the fresh desktop about the
  // incumbent web client (notifyDesktopOfWeb with the same flag). Consume
  // that notice too: its listener must attach before the register message
  // goes out, so the helper-free open-then-register sequence is used here
  // instead of registerDesktop (which settles the registered frame first).
  closeSocket(desktop.ws);
  const reregisteredSocket = await openSocket();
  const reregistered = nextMessage(reregisteredSocket, "desktop_endpoint_registered");
  const renotify = nextMessage(reregisteredSocket, "web_client_connected");
  reregisteredSocket.send(JSON.stringify({
    v: 2,
    type: "desktop_endpoint_register",
    endpoint_id: endpointId,
    access_token: accessToken,
    desktop_secret: desktopSecret,
  }));
  t.after(() => closeSocket(reregisteredSocket));
  const reregisteredFrame = await reregistered;
  assert.equal(reregisteredFrame.web_client_connected, true);
  assert.equal(reregisteredFrame.web_rejoining, true);
  assert.deepEqual(await renotify, {
    v: 2,
    type: "web_client_connected",
    endpoint_id: endpointId,
    lease_id: rejoined.joined.lease_id,
    stream_epoch: null,
    after_seq: 0,
    web_rejoining: true,
  });
});
