import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { createDiagnosticWriter, copyBrowserDiagnosticsToLedger, diagnosticText, observeBrowser } from './helpers/browser-diagnostics.mjs';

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
