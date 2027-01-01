import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import tls from 'node:tls';
import { once } from 'node:events';
import { spawnSync } from 'node:child_process';
import { createConnection } from 'node:net';
import test from 'node:test';
import { createServer as createTcpServer } from './helpers/net-fixture.mjs';
import { createServer as createHttpServer } from './helpers/http-fixture.mjs';
import { createServer as createHttpsServer } from './helpers/https-fixture.mjs';
import { ownedDirectory } from './helpers/fixture-scope.mjs';

const httpsFixture = new URL('./helpers/https-fixture.mjs', import.meta.url).href;
const scopeFixture = new URL('./helpers/fixture-scope.mjs', import.meta.url).href;

async function listen(server) {
  const ready = once(server, 'listening');
  server.listen(0, '127.0.0.1');
  await ready;
  return server.address().port;
}

const close = server => new Promise((resolve, reject) => {
  server.close(error => error ? reject(error) : resolve());
});

test('TCP fixture close waits for acknowledgement and leaves an independent listener alive', async () => {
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

test('credential-less HTTPS fixture preserves listen and close callback contracts', async () => {
  // The helper carries no certificate and none exists in the repository, so
  // this leg pins the ownership contract only — never a TLS handshake.
  const server = createHttpsServer();
  const port = await listen(server);
  assert.ok(port > 0);
  await close(server);
  assert.equal(server.listening, false);
  assert.equal(server.address(), null);
});

test('an HTTPS fixture without credentials cannot complete a TLS handshake', async () => {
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

test('an HTTPS fixture files its own receipt kind', t => {
  const directory = ownedDirectory('https-receipt');
  t.after(() => directory.remove());
  const ledger = path.join(directory.path, 'receipts');
  fs.mkdirSync(ledger);
  const source = [
    `const { createServer } = await import(${JSON.stringify(httpsFixture)});`,
    `const { fixtureScope } = await import(${JSON.stringify(scopeFixture)});`,
    "const server = createServer(() => {});",
    "await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));",
    "await fixtureScope.close();",
  ].join('\n');
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', source], {
    env: { ...process.env, PINVOU_CI_RESOURCE_LEDGER: ledger }, encoding: 'utf8', timeout: 30_000,
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  const receipts = fs.readdirSync(ledger).map(name => JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8')));
  assert.deepEqual(receipts.map(receipt => receipt.kind), ['https']);
  assert.deepEqual(receipts.map(receipt => receipt.state), ['released']);
});

test('a second close reports Node ERR_SERVER_NOT_RUNNING instead of a memoised success', async () => {
  const server = createTcpServer();
  await listen(server);
  await close(server);
  await assert.rejects(close(server), error => error.code === 'ERR_SERVER_NOT_RUNNING');
});

test('an in-flight response cannot stall teardown past the connection grace period', async t => {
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
  const started = Date.now();
  let stallTimer;
  try {
    await Promise.race([
      close(server),
      new Promise((_, reject) => {
        stallTimer = setTimeout(() => reject(new Error('teardown stalled')), 15_000);
      }),
    ]);
  } finally {
    // When close() wins the race, the loser's refed timeout would otherwise
    // stay scheduled for its full 15s and hold the loop open well past the
    // end of this file.
    clearTimeout(stallTimer);
    client.destroy();
  }
  assert.ok(Date.now() - started < 15_000, 'an in-flight response must not stall teardown');
  assert.equal(server.listening, false);
});

test('a callback-less close failure is reported without an uncaught exception', t => {
  // The lease must never emit 'error' on a server that has no listener for it:
  // that throws inside the rejection handler and kills the runner with an
  // unattributable stack. A stubbed close() reproduces a real close failure
  // without depending on any external recording subsystem.
  // Isolate the probe's receipt ledger so a shared ambient CI ledger only
  // records resources owned by the suite itself.
  const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-server-probe-'));
  t.after(() => fs.rmSync(probeDir, { recursive: true, force: true }));
  const ledger = path.join(probeDir, 'ledger');
  fs.mkdirSync(ledger);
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
    env: { ...process.env, PINVOU_CI_RESOURCE_LEDGER: ledger },
  });
  assert.match(result.stdout, /SURVIVED/u, result.stdout + result.stderr);
  assert.doesNotMatch(result.stderr, /Emitted 'error' event on Server instance/u);
});
