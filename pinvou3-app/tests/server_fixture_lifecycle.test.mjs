import assert from 'node:assert/strict';
import tls from 'node:tls';
import { once } from 'node:events';
import { createConnection } from 'node:net';
import { spawnSync } from 'node:child_process';
import test from 'node:test';
import { createServer as createTcpServer } from './helpers/net-fixture.mjs';
import { createServer as createHttpServer } from './helpers/http-fixture.mjs';
import { createServer as createHttpsServer } from './helpers/https-fixture.mjs';

async function listen(server) {
  const ready = once(server, 'listening');
  server.listen(0, '127.0.0.1');
  await ready;
  return server.address().port;
}

const close = server => new Promise((resolve, reject) => {
  server.close(error => error ? reject(error) : resolve());
});

test('TCP fixture close waits for acknowledgement and leaves an independent listener alive', { timeout: 30_000 }, async () => {
  const first = createTcpServer();
  const second = createTcpServer(socket => socket.end('independent fixture'));
  let client;
  try {
    const ports = await Promise.all([listen(first), listen(second)]);
    assert.notEqual(ports[0], ports[1]);
    await close(first);
    assert.equal(first.listening, false);
    assert.equal(second.listening, true);
    client = createConnection({host: '127.0.0.1', port: ports[1]});
    const [data] = await once(client, 'data');
    assert.equal(data.toString(), 'independent fixture');
    await once(client, 'close');
  } finally {
    client?.destroy();
    // first is already retired: a second close now reports Node's own
    // ERR_SERVER_NOT_RUNNING instead of a memoised success.
    await close(second);
    await assert.rejects(close(first), error => error.code === 'ERR_SERVER_NOT_RUNNING');
  }
});

test('credential-less HTTPS fixture preserves listen and close callback contracts', { timeout: 30_000 }, async () => {
  // The helper carries no certificate and none exists in the repository, so
  // this leg pins the ownership contract only — never a TLS handshake.
  const server = createHttpsServer();
  const port = await listen(server);
  assert.ok(port > 0);
  await close(server);
  assert.equal(server.listening, false);
  assert.equal(server.address(), null);
});

test('an HTTPS fixture without credentials cannot complete a TLS handshake', { timeout: 30_000 }, async () => {
  const server = createHttpsServer();
  const port = await listen(server);
  const socket = tls.connect({ host: '127.0.0.1', port, rejectUnauthorized: false });
  try {
    const [error] = await once(socket, 'error');
    // The alert code's spelling is Node-version dependent (Node 22 prefixes
    // the SSL/ segment; newer builds omit it). The contract is "the handshake
    // fails with a TLS alert", not one literal string.
    assert.match(error.code, /^ERR_SSL_(SSL\/)?TLS_ALERT_HANDSHAKE_FAILURE$/u);
  } finally {
    // Cleanup must run even when the assertion fails: a leaked listening
    // server keeps the event loop alive past the beforeExit safety net and
    // hangs the whole node --test run after its results were already printed.
    socket.destroy();
    await close(server).catch(error => { console.error(error); });
  }
  assert.equal(server.listening, false);
});

test('a second close reports Node ERR_SERVER_NOT_RUNNING instead of a memoised success', { timeout: 30_000 }, async () => {
  const server = createTcpServer();
  await listen(server);
  await close(server);
  await assert.rejects(close(server), error => error.code === 'ERR_SERVER_NOT_RUNNING');
});

test('an in-flight response cannot stall teardown past the connection grace period', { timeout: 30_000 }, async t => {
  const server = createHttpServer((request, response) => {
    response.writeHead(200, { 'content-type': 'text/plain' });
    response.write('partial');
    // Never end: an SSE/streaming shape that used to hold close() for the
    // whole 30s fixture deadline and file a misleading unconfirmed receipt.
  });
  const port = await listen(server);
  const client = createConnection({ host: '127.0.0.1', port });
  t.after(() => client.destroy());
  await once(client, 'connect');
  client.write('GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n');
  await once(client, 'data');
  // The race's own rejection IS the stall guard: a close that outlives the
  // grace budget fails the leg with 'teardown stalled'. A wall-clock assert
  // here sat after the race, so it could only observe close having won —
  // strictly under the race budget by construction — and could never fail.
  try {
    await Promise.race([
      close(server),
      new Promise((_, reject) => { setTimeout(() => reject(new Error('teardown stalled')), 15_000); }),
    ]);
  } finally { client.destroy(); }
  assert.equal(server.listening, false);
});

test('a callback-less close failure is reported without an uncaught exception', { timeout: 60_000 }, () => {
  // The lease must never emit 'error' on a server that has no listener for it:
  // that throws inside the rejection handler and kills the runner with an
  // unattributable stack. A stubbed close() reproduces a real close failure
  // without depending on any external recording subsystem.
  const ownedServer = new URL('./helpers/owned-server.mjs', import.meta.url).href;
  const source = [
    "const { createServer } = await import('node:net');",
    `const { ownServer } = await import(${JSON.stringify(ownedServer)});`,
    'const server = createServer(() => {});',
    'server.close = callback => { queueMicrotask(() => callback(new Error("simulated close failure"))); return server; };',
    "ownServer(server, 'tcp');",
    'server.close();',
    "setTimeout(() => console.log('SURVIVED'), 100);",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], {
    encoding: 'utf8', timeout: 30_000,
  });
  assert.match(result.stdout, /SURVIVED/u, result.stdout + result.stderr);
  assert.doesNotMatch(result.stderr, /Emitted 'error' event on Server instance/u);
});

