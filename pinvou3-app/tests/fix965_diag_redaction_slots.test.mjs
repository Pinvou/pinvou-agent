import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { createDiagnosticWriter, copyBrowserDiagnosticsToLedger, diagnosticText, observeBrowser, snapshotDocument } from './helpers/browser-diagnostics.mjs';

const baseLimits = { browsers: 32, bytes: 256 * 1024, events: 128, pages: 3, dom: 64 * 1024, image: 256 * 1024, captureMs: 200 };

function tempRoot(t, label) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), label));
  t.after(() => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }));
  return root;
}

test('Authorization Bearer/Basic/Digest and multi-pair Cookie headers are fully redacted', () => {
  const cases = [
    ['Authorization: Bearer abcdefghijklmnopqrstuvwxyz123456', ['abcdefghijklmnopqrstuvwxyz123456']],
    ['Authorization: Basic dXNlcjpzdXBlcnNlY3JldHBhc3N3b3Jk', ['dXNlcjpzdXBlcnNlY3JldHBhc3N3b3Jk']],
    ['authorization: bearer abcdefghijklmnopqrstuvwxyz123456', ['abcdefghijklmnopqrstuvwxyz123456']],
    ['Proxy-Authorization: Digest abcdefghijklmnopqrstuvwxyz123456', ['abcdefghijklmnopqrstuvwxyz123456']],
    ['Cookie: session=supersecretvalue123; theme=light; uid=42', ['supersecretvalue123', 'theme=light', 'uid=42']],
    ['Set-Cookie: sid=supersecretvalue123; Path=/; theme=light', ['supersecretvalue123', 'theme=light']],
    ['Cookie: "session=supersecretvalue123; uid=42"', ['supersecretvalue123', 'uid=42']],
    ['Cookie: session=supersecretvalue123; theme=light; uid=42\r\nAuthorization: Bearer abcdefghijklmnopqrstuvwxyz123456', ['supersecretvalue123', 'theme=light', 'uid=42', 'abcdefghijklmnopqrstuvwxyz123456']],
  ];
  for (const [input, secrets] of cases) {
    const output = diagnosticText(input);
    assert.ok(output.includes('[redacted]'), output);
    for (const secret of secrets) assert.ok(!output.includes(secret), `${input} leaked ${secret} in ${output}`);
  }
});

test('new SECRET pattern used for DOM text redaction also redacts auth and cookie headers', async t => {
  const ledger = tempRoot(t, 'fix965-dom-secret-');
  class Page extends EventEmitter {
    url() { return 'http://127.0.0.1:1234/dom'; }
    async evaluate(fn, options) {
      const re = new RegExp(options.secretPattern, 'gi');
      const text = 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz123456 | Cookie: session=supersecretvalue123; theme=light; uid=42'.replace(re, '[redacted]');
      return { captureId: null, url: this.url(), title: text, readyState: 'complete', elements: 1, html: `<p>${text}</p>` };
    }
    async screenshot() { return Buffer.from('img'); }
  }
  const page = new Page();
  const browser = Object.assign(new EventEmitter(), { async pages() { return [page]; }, browserContexts: () => [] });
  const diagnostics = observeBrowser(browser, { ledger, limits: baseLimits, emit() {} });
  await new Promise(resolve => { setImmediate(resolve); });
  await diagnostics.close();
  const root = path.join(ledger, 'browser-diagnostics');
  const dir = fs.readdirSync(root).find(name => name.startsWith('browser-'));
  const all = fs.readdirSync(path.join(root, dir)).filter(name => !name.endsWith('.jpg')).map(name => fs.readFileSync(path.join(root, dir, name), 'utf8')).join('\n');
  for (const secret of ['abcdefghijklmnopqrstuvwxyz123456', 'supersecretvalue123', 'theme=light', 'uid=42']) assert.ok(!all.includes(secret), secret);
});

test('redaction regexes stay linear on long whitespace and header runs', () => {
  const inputs = [
    'Authorization: Bearer ' + ' '.repeat(200_000),
    'Cookie: ' + 'a=1; '.repeat(40_000),
    'Cookie ' + ' '.repeat(200_000) + '"',
    ('authorization: ' + ' '.repeat(2000) + '\r\n').repeat(80),
  ];
  for (const input of inputs) {
    const started = performance.now();
    diagnosticText(input, 4000);
    const elapsed = performance.now() - started;
    assert.ok(elapsed < 500, `redaction took ${elapsed}ms for length ${input.length}`);
  }
});

test('writer write() rejects path traversal, separators and non-allowlisted filenames including fake receipts', t => {
  const base = tempRoot(t, 'fix965-write-guard-');
  const ledger = path.join(base, 'ledger');
  fs.mkdirSync(ledger);
  const writer = createDiagnosticWriter(ledger, baseLimits);
  assert.ok(writer);
  t.after(() => writer.finish());
  for (const bad of ['../../../outside-ledger.txt', '../../fake-receipt.json', 'fake-receipt.json', 'browser-diagnostics/fake.json', 'nested/events.ndjson', 'a\\b.txt', '..', '.', '', 'page-abc.dom.txt', 'other.txt']) {
    assert.throws(() => writer.write(bad, 'payload'), /invalid diagnostic filename/, `expected rejection for ${bad}`);
  }
  assert.ok(!fs.existsSync(path.join(base, 'outside-ledger.txt')));
  assert.deepEqual(fs.readdirSync(ledger).filter(name => name.endsWith('.json')), []);
  assert.ok(writer.write('page-1.dom.txt', '<body>ok</body>'));
  writer.record({ kind: 'console', text: 'hello' });
  writer.finish();
  assert.ok(fs.existsSync(path.join(writer.directory, 'summary.txt')));
});

test('writer budget bounds concurrent open writers, releases on finish and never reuses closed directories', t => {
  const ledger = tempRoot(t, 'fix965-slots-');
  const cap = { ...baseLimits, browsers: 4 };
  const open = [createDiagnosticWriter(ledger, cap), createDiagnosticWriter(ledger, cap), createDiagnosticWriter(ledger, cap), createDiagnosticWriter(ledger, cap)];
  assert.ok(open.every(Boolean));
  assert.equal(createDiagnosticWriter(ledger, cap), null, 'fifth concurrent writer exceeds budget of 4');
  const firstDir = open[0].directory;
  open[0].record({ kind: 'console', text: 'first evidence' });
  open[0].finish();
  assert.ok(fs.existsSync(path.join(firstDir, 'summary.txt')));
  const replacement = createDiagnosticWriter(ledger, cap);
  assert.ok(replacement, 'finishing a writer releases its concurrency budget');
  assert.ok(!open.map(w => w.directory).includes(replacement.directory), 'replacement writer gets a fresh directory');
  for (const w of open.slice(1)) w.finish();
  replacement.finish();

  // Far more sequential writers and retries than LIMITS.browsers must all persist evidence.
  const sequentialDirs = [];
  for (let i = 0; i < 40; i++) {
    const w = createDiagnosticWriter(ledger, { ...baseLimits, browsers: 32 });
    assert.ok(w, `sequential writer ${i} must not starve`);
    w.record({ kind: 'console', text: `run ${i}` });
    w.finish({ pages: 0 });
    sequentialDirs.push(w.directory);
  }
  assert.equal(new Set(sequentialDirs).size, 40);
  for (const dir of sequentialDirs) {
    const summary = JSON.parse(fs.readFileSync(path.join(dir, 'summary.txt'), 'utf8'));
    assert.equal(summary.events, 1);
    assert.ok(fs.existsSync(path.join(dir, 'events.ndjson')));
  }
});

test('copyBrowserDiagnosticsToLedger leaves no partial destination when a later copy fails', t => {
  const root = tempRoot(t, 'fix965-copy-atomic-');
  const source = path.join(root, 'source'), target = path.join(root, 'target');
  fs.mkdirSync(path.join(source, 'browser-diagnostics', 'browser-1'), { recursive: true });
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-1', 'a-first.txt'), 'ok');
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-1', 'z-later.txt'), 'boom');
  fs.mkdirSync(path.join(target, 'browser-diagnostics', 'browser-1'), { recursive: true });
  fs.writeFileSync(path.join(target, 'browser-diagnostics', 'browser-1', 'summary.txt'), 'sentinel');

  const originalCopy = fs.copyFileSync;
  fs.copyFileSync = (from, to, mode) => {
    if (path.basename(from) === 'z-later.txt') throw new Error('controlled copy failure');
    return originalCopy(from, to, mode);
  };
  try {
    assert.throws(() => copyBrowserDiagnosticsToLedger(source, target), /controlled copy failure/);
  } finally {
    fs.copyFileSync = originalCopy;
  }
  assert.deepEqual(fs.readdirSync(path.join(target, 'browser-diagnostics')), ['browser-1']);
  assert.equal(fs.readFileSync(path.join(target, 'browser-diagnostics', 'browser-1', 'summary.txt'), 'utf8'), 'sentinel');
});

test('JSON double- and single-quoted secret keys and multi-header lines are fully redacted', () => {
  const basicToken = Buffer.from('probe-user:probe-redaction-pass').toString('base64');
  const cases = [
    ['{"Cookie":"session=1; theme=2"}', ['session=1', 'theme=2']],
    ["{'Cookie': 'session=abcsecret123; theme=light'}", ['abcsecret123', 'theme=light']],
    [`{"authorization":"Basic ${basicToken}"}`, [basicToken]],
    [`{"proxy-authorization":"Basic ${basicToken}"}`, [basicToken]],
    [`{'authorization': 'Basic ${basicToken}'}`, [basicToken]],
    [`{'proxy-authorization': 'Bearer abcdefghijklmnopqrstuvwxyz123456'}`, ['abcdefghijklmnopqrstuvwxyz123456']],
    ['{"password":"hunter2secretvalue"}', ['hunter2secretvalue']],
    ["{'password': 'hunter2secretvalue'}", ['hunter2secretvalue']],
    ['{"token":"tokensecretvalue123456"}', ['tokensecretvalue123456']],
    ["{'token': 'tokensecretvalue123456'}", ['tokensecretvalue123456']],
    ['{"api_key":"apikeysecretvalue123"}', ['apikeysecretvalue123']],
    ['{"secret":"secretvalue999888"}', ['secretvalue999888']],
    [
      `headers = {"Cookie": "session=supersecretvalue123; theme=light; uid=42", "Authorization": "Basic ${basicToken}", "password": "hunter2secretvalue", 'token': 'tokensecretvalue123456'}`,
      ['supersecretvalue123', 'theme=light', 'uid=42', basicToken, 'hunter2secretvalue', 'tokensecretvalue123456'],
    ],
  ];
  for (const [input, secrets] of cases) {
    const output = diagnosticText(input);
    assert.ok(output.includes('[redacted]'), `${input} -> ${output}`);
    for (const secret of secrets) assert.ok(!output.includes(secret), `JSON leak: ${input} leaked ${secret} in ${output}`);
  }
  const multi = diagnosticText(cases.at(-1)[0]);
  assert.equal((multi.match(/\[redacted\]/g) || []).length, 4, `each header redacted independently without swallowing neighbours: ${multi}`);
});

test('Digest authorization headers and JSON Digest values redact all quoted parameters', () => {
  const inputs = [
    'Proxy-Authorization: Digest username="u", nonce="n"',
    'Authorization: Digest username="admin", realm="corp", nonce="s3cr3t-nonce", uri="/", response="deadbeefcafe"',
    JSON.stringify({ authorization: 'Digest username="adminuser", nonce="s3cr3t-nonce", response="deadbeefcafe"' }),
    JSON.stringify({ 'proxy-authorization': 'Digest username="adminuser", realm="corp", nonce="s3cr3t-nonce", response="deadbeefcafe"' }),
    "{'authorization': 'Digest username=\"adminuser\", nonce=\"s3cr3t-nonce\", response=\"deadbeefcafe\"'}",
  ];
  for (const input of inputs) {
    const output = diagnosticText(input);
    assert.ok(output.includes('[redacted]'), `${input} -> ${output}`);
    for (const secret of ['nonce', 'username', 's3cr3t-nonce', 'deadbeefcafe', 'adminuser']) {
      if (input.includes(secret)) assert.ok(!output.includes(secret), `Digest leaked ${secret}: ${input} -> ${output}`);
    }
    assert.ok(!output.includes('response='), `Digest response hash leaked: ${output}`);
  }
});

test('real snapshotDocument masks JSON and Digest headers in DOM text nodes via SECRET', async t => {
  const ledger = tempRoot(t, 'fix965-dom-json-secret-');
  let secretPattern = '';
  class ProbePage extends EventEmitter {
    url() { return 'http://127.0.0.1:1234/dom'; }
    async evaluate(fn, options) {
      if (options && options.secretPattern) secretPattern = options.secretPattern;
      return null;
    }
    async screenshot() { return Buffer.from('img'); }
  }
  const probePage = new ProbePage();
  const browser = Object.assign(new EventEmitter(), { async pages() { return [probePage]; }, browserContexts: () => [] });
  const diagnostics = observeBrowser(browser, { ledger, limits: baseLimits, emit() {} });
  await new Promise(resolve => { setImmediate(resolve); });
  await diagnostics.close();
  assert.ok(secretPattern);

  const text = '{"Cookie":"session=supersecretvalue123; theme=light", "password":"hunter2secretvalue"} {"authorization":"Digest username=\\"adminuser\\", nonce=\\"s3cr3t-nonce\\", response=\\"deadbeefcafe\\""}';
  const textNode = { data: text };
  const clone = { attributes: [], querySelectorAll: () => [], matches: () => false, get outerHTML() { return `<body>${textNode.data}</body>`; } };
  const previous = ['document', 'location', 'NodeFilter'].map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]);
  Object.defineProperty(globalThis, 'document', { configurable: true, value: {
    documentElement: { cloneNode: () => clone, setAttribute() {} },
    head: { appendChild() {} },
    body: { querySelectorAll: () => ({ length: 1 }) },
    createElement: () => ({ textContent: '' }),
    createTreeWalker: () => { let done = false; return { nextNode: () => { if (done) return null; done = true; return textNode; } }; },
    scripts: [],
    title: 'fixture',
  } });
  Object.defineProperty(globalThis, 'location', { configurable: true, value: { hostname: '127.0.0.1', protocol: 'http:', href: 'http://127.0.0.1/' } });
  Object.defineProperty(globalThis, 'NodeFilter', { configurable: true, value: { SHOW_TEXT: 4 } });
  try {
    const snapshot = snapshotDocument({ maxCharacters: 8192, secretPattern, maskForScreenshot: true });
    assert.ok(snapshot);
    for (const secret of ['supersecretvalue123', 'theme=light', 'hunter2secretvalue', 'adminuser', 's3cr3t-nonce', 'deadbeefcafe']) {
      assert.ok(!textNode.data.includes(secret), `DOM text leaked ${secret}: ${textNode.data}`);
      assert.ok(!snapshot.html.includes(secret), `DOM html leaked ${secret}: ${snapshot.html}`);
    }
  } finally {
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  }
});

test('new redaction patterns stay well under 50ms on 50k-200k adversarial strings', () => {
  const inputs = [
    'authorization' + ' '.repeat(200_000),
    'proxy-authorization' + '"' + ' '.repeat(200_000),
    'cookie' + ' '.repeat(200_000),
    'password' + ' '.repeat(200_000),
    'Authorization: Digest ' + 'a'.repeat(199_980),
    '{"Cookie":"' + 'a'.repeat(199_990),
    '{"password":"' + 'a'.repeat(199_988),
    ('password:"' + 'a'.repeat(100) + ' ').repeat(1750),
  ];
  const timings = [];
  for (const input of inputs) {
    const started = performance.now();
    diagnosticText(input, 1600);
    const elapsed = performance.now() - started;
    timings.push(elapsed);
    assert.ok(elapsed < 50, `redaction took ${elapsed.toFixed(2)}ms on adversarial input of length ${input.length}`);
  }
  console.log(`[fix965-redos] ${timings.map(ms => ms.toFixed(2)).join(', ')} ms (max ${Math.max(...timings).toFixed(2)} ms)`);
});
