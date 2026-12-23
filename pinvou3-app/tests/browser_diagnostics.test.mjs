import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { observeBrowser, closeTeardownLegs, copyBrowserDiagnosticsToLedger, createDiagnosticWriter, diagnosticText, diagnosticUrl, snapshotDocument } from './helpers/browser-diagnostics.mjs';
import { findBrowserExecutable } from './helpers/browser-executable.mjs';

const limits = { bytes: 8192, events: 8, pages: 3, dom: 2048, image: 256, captureMs: 20 };
function setup(t, options = {}) {
  const ledger = fs.mkdtempSync(path.join(os.tmpdir(), 'browser-diagnostics-test-'));
  t.after(() => fs.rmSync(ledger, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }));
  const order = [], emitted = [], captureOptions = [];
  class Page extends EventEmitter {
    url() { return 'http://127.0.0.1:1234/fixture?token=private#fragment'; }
    // Same document by default: the identity probe reads back the id the
    // snapshot stamped. Setting liveCaptureId (null, or another id) simulates
    // a navigation landing on a different document between snapshot and
    // screenshot — exactly the race the capture fence guards.
    captureId = 'fixture-capture-0001';
    liveCaptureId = this.captureId;
    async evaluate(fn, options) {
      if (options && options.secretPattern !== undefined) {
        order.push('snapshot'); captureOptions.push(options);
        return { captureId: this.captureId, url: this.url(), title: 'fixture', readyState: 'complete', elements: 3, html: '<body>controlled DOM Bearer confidential</body>' };
      }
      return this.liveCaptureId ?? null;
    }
    async screenshot() { order.push('screenshot'); return Buffer.from('controlled-image'); }
    async close(...args) { order.push('native-page-close'); return args; }
    async waitForSelector(...args) { this.waitArguments = args;if (this.waitError) throw this.waitError;return 'native-result'; }
  }
  const page = new Page();
  const context = { async newPage() { return page; }, async pages() { return [page]; }, async close() { order.push('native-context-close'); return 'context-result'; } };
  const browser = Object.assign(new EventEmitter(), { async newPage() { return page; }, async pages() { return []; }, async createBrowserContext() { return context; } });
  const diagnostics = observeBrowser(browser, { ledger, limits, emit: line => emitted.push(line), ...options });
  const files = () => {
    const root = path.join(ledger, 'browser-diagnostics');
    if (!fs.existsSync(root)) return [];
    // Root-level notices (an exhausted ledger) are not evidence directories.
    return fs.readdirSync(root).filter(entry => fs.statSync(path.join(root, entry)).isDirectory()).flatMap(directory => fs.readdirSync(path.join(root, directory)).map(name => ({ name, data: fs.readFileSync(path.join(root, directory, name), 'utf8') })));
  };
  return { ledger, page, context, browser, diagnostics, order, files, emitted, captureOptions };
}

test('URL and error text discard credentials, query, fragments and common secret forms', () => {
  assert.equal(diagnosticUrl('https://user:password@example.invalid/a?access_token=private#secret'), 'https://example.invalid/a');
  assert.equal(diagnosticUrl('http://192.168.1.2/a?x=y'), 'http://[private-host]/a');
  assert.equal(diagnosticUrl('data:text/plain,secret'), '[data]');
  assert.equal(diagnosticUrl('https://[fd00::1]/a'), 'https://[private-host]/a');
  const text = diagnosticText('Bearer confidential token=another wss://user:password@example.invalid/ws?ticket=third#fourth');
  for (const value of ['confidential', 'another', 'password', 'third', 'fourth']) assert.ok(!text.includes(value), text);
});

test('secret redaction stays linear on adversarial JWT-shaped input', () => {
  // 96k characters of repeated "eyJ" starts with no dot segment: the JWT
  // alternative used to re-scan the whole tail from every start position.
  const input = 'eyJa'.repeat(24_000);
  const started = performance.now();
  const text = diagnosticText(input, 1600);
  const elapsed = performance.now() - started;
  assert.ok(elapsed < 500, `redaction took ${elapsed}ms`);
  assert.equal(text.length, 1600);
  const token = diagnosticText('prefix eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl suffix');
  assert.ok(!token.includes('c2lnbmF0dXJl'), token);
  assert.ok(token.includes('[redacted]'), token);
});

test('shared newPage captures browser errors and last DOM before close without reading headers or handles', async t => {
  const f = setup(t);const page = await f.browser.newPage();
  page.emit('console', { type: () => 'error', text: () => 'module failed token=canaryvalue', args() { throw new Error('must not evaluate arguments'); } });
  page.emit('pageerror', new Error('controlled JavaScript failure'));
  page.emit('requestfailed', { url: () => 'http://127.0.0.1/missing?secret=canaryvalue', method: () => 'GET', resourceType: () => 'script', failure: () => ({ errorText: 'net::ERR_CONNECTION_RESET' }), headers() { throw new Error('must not read headers'); } });
  page.emit('response', { status: () => 503, url: () => 'http://127.0.0.1/module?token=canaryvalue' });
  assert.deepEqual(await page.close('original-argument'), ['original-argument']);
  await f.diagnostics.close();
  assert.ok(f.order.indexOf('snapshot') < f.order.indexOf('native-page-close'));
  const events = f.files().filter(x => x.name === 'events.ndjson').flatMap(x => x.data.trim().split('\n').map(JSON.parse));
  for (const kind of ['console', 'pageerror', 'requestfailed', 'http-error', 'page-state']) assert.ok(events.some(x => x.kind === kind), kind);
  assert.ok(f.files().some(x => x.name.endsWith('.dom.txt') && x.data.includes('controlled DOM')));
  assert.ok(f.files().some(x => x.name.endsWith('.jpg')));
  assert.ok(!f.files().map(x => x.data).join('').includes('canaryvalue'));
  assert.ok(!f.files().map(x => x.data).join('').includes('confidential'));
});

test('incognito context close captures pages before disposing them and keeps native return value', async t => {
  const f = setup(t);const context = await f.browser.createBrowserContext();await context.newPage();
  assert.equal(await context.close(), 'context-result');await f.diagnostics.close();
  assert.ok(f.order.indexOf('snapshot') < f.order.indexOf('native-context-close'));
});

test('a stalled capture is bounded and never prevents native close', async t => {
  const f = setup(t);await f.browser.newPage();f.page.evaluate = () => new Promise(() => {});
  await f.page.close();await f.diagnostics.close();
  assert.ok(f.order.includes('native-page-close'));
  assert.ok(f.files().some(x => x.name === 'events.ndjson' && x.data.includes('capture-timeout')));
});

test('non-loopback pages retain only event metadata, never DOM or screenshots', async t => {
  const f = setup(t);await f.browser.newPage();f.page.url = () => 'https://example.invalid/account?token=private';
  f.page.evaluate = () => { throw new Error('must not inspect remote page'); };
  await f.diagnostics.close();assert.equal(f.order.length, 0);
  assert.ok(f.files().some(x => x.data.includes('not a loopback fixture')));
  assert.ok(f.files().every(x => !x.name.endsWith('.dom.txt') && !x.name.endsWith('.jpg')));
});

test('event/byte limits keep an omission summary and diagnostics are not lifecycle JSON receipts', t => {
  const f = setup(t);const writer = createDiagnosticWriter(f.ledger, { bytes: 2048, events: 4 });
  for (let n = 0; n < 100; n++) writer.record({ kind: 'console', text: 'x'.repeat(300) });
  writer.finish();const files = fs.readdirSync(writer.directory);
  assert.ok(files.includes('summary.txt'));assert.ok(files.every(name => !name.endsWith('.json')));
  assert.ok(files.reduce((sum, name) => sum + fs.statSync(path.join(writer.directory, name)).size, 0) <= 2048);
  const summary = JSON.parse(fs.readFileSync(path.join(writer.directory, 'summary.txt')));
  assert.ok(summary.omitted > 0);assert.equal(summary.events, 4);
});

test('diagnostic callback failures and unavailable output do not alter native close', async t => {
  const f = setup(t);await f.browser.newPage();
  assert.doesNotThrow(() => f.page.emit('console', { type() { throw new Error('controlled capture race'); } }));
  fs.rmSync(path.join(f.ledger, 'browser-diagnostics'), { recursive: true });
  await f.page.close();await f.diagnostics.close();assert.ok(f.order.includes('native-page-close'));
});

test('no error listener is installed that could swallow a native page crash', async t => {
  const f = setup(t);await f.browser.newPage();
  assert.throws(() => f.page.emit('error', new Error('original crash')), /original crash/);
  await f.diagnostics.close();
});

test('a symbolic ledger is rejected without writing into its target', t => {
  const f = setup(t);const alias = path.join(f.ledger, 'alias');const target = path.join(f.ledger, 'target');fs.mkdirSync(target);
  fs.symlinkSync(target, alias, process.platform === 'win32' ? 'junction' : 'dir');
  assert.equal(createDiagnosticWriter(alias), null);assert.deepEqual(fs.readdirSync(target), []);
});

test('a ledger bounds browser reservations across independent writers', t => {
  const f = setup(t);
  const cap = { ...limits, browsers: 2 };
  assert.ok(createDiagnosticWriter(f.ledger, cap));
  assert.equal(createDiagnosticWriter(f.ledger, cap), null);
  assert.equal(fs.readdirSync(path.join(f.ledger, 'browser-diagnostics')).length, 2);
});

test('a rejected wait preserves its error and captures pending requests without mutating a retriable page', async t => {
  const f = setup(t);const page = await f.browser.newPage();
  const original = new Error('controlled selector timeout token=private');page.waitError = original;
  const request = { url: () => 'http://127.0.0.1/entry.jsx?token=private', resourceType: () => 'script' };
  page.emit('request', request);
  const options = { timeout: 1, custom: 'argument-private' };
  await assert.rejects(page.waitForSelector('#ready', options), error => error === original);
  assert.deepEqual(page.waitArguments, ['#ready', options]);
  assert.equal(f.captureOptions[0].maskForScreenshot, false);
  assert.ok(!f.order.includes('screenshot'));
  const record = JSON.parse(f.emitted[0].split('[browser-fixture-diagnostic] ')[1]);
  assert.equal(record.method, 'waitForSelector');assert.equal(record.snapshot.elements, 3);
  assert.equal(record.pending[0].url, 'http://127.0.0.1/entry.jsx');
  assert.ok(!f.emitted.join('').includes('private'));
  page.waitError = undefined;assert.equal(await page.waitForSelector('#retry'), 'native-result');
  await page.close();await f.diagnostics.close();
  assert.ok(f.files().some(file => file.name.startsWith('failure-') && file.name.endsWith('.dom.txt')));
});

test('failure diagnostics still reach stderr after browser slots or artifact storage are exhausted', async t => {
  const f = setup(t, { limits: { ...limits, browsers: 0 } });const page = await f.browser.newPage();
  page.waitError = new Error('original wait failure');
  for (let n = 0; n < 8; n++) await assert.rejects(page.waitForSelector('#ready'), error => error === page.waitError);
  assert.equal(f.emitted.length, limits.pages);
  assert.ok(f.emitted.every(line => Buffer.byteLength(line) < 15_000));
  assert.ok(f.emitted.every(line => JSON.parse(line.split('[browser-fixture-diagnostic] ')[1]).method === 'waitForSelector'));
  await f.diagnostics.close();
});

test('snapshot failure or an unavailable stderr sink cannot replace a native rejection', async t => {
  const f = setup(t, { emit() { throw new Error('output unavailable'); } });const page = await f.browser.newPage();
  page.waitError = new Error('original wait failure');page.evaluate = () => new Promise(() => {});
  await assert.rejects(page.waitForSelector('#ready'), error => error === page.waitError);
  await f.diagnostics.close();
});

test('a failed later page is captured even after the ordinary page snapshot limit', async t => {
  const f = setup(t);await f.browser.newPage();let late;
  for (let n = 0; n < limits.pages; n++) {
    late = new f.page.constructor();
    f.browser.emit('targetcreated', { page: async () => late });
    await new Promise(resolve => { setImmediate(resolve); });
  }
  late.waitError = new Error('late page timeout');
  await assert.rejects(late.waitForSelector('#ready'), error => error === late.waitError);
  const value = JSON.parse(f.emitted[0].split('[browser-fixture-diagnostic] ')[1]);
  assert.ok(value.page > limits.pages);assert.equal(value.snapshot.elements, 3);
  assert.ok(f.files().some(file => file.name.startsWith('failure-') && file.name.endsWith('.dom.txt')));
  await f.diagnostics.close();
});

test('failed module evidence survives successful import traffic and the event file limit', async t => {
  const f = setup(t);const page = await f.browser.newPage();
  page.emit('requestfailed', { url: () => 'http://127.0.0.1/entry.jsx?token=private', method: () => 'GET', resourceType: () => 'script', failure: () => ({ errorText: 'net::ERR_NETWORK_CHANGED' }) });
  for (let n = 0; n < 300; n++) {
    const request = { url: () => `http://127.0.0.1/module-${n}.js`, resourceType: () => 'script' };
    page.emit('request', request);page.emit('requestfinished', request);
  }
  page.waitError = new Error('blank page timeout');
  await assert.rejects(page.waitForSelector('#ready'), error => error === page.waitError);
  const value = JSON.parse(f.emitted[0].split('[browser-fixture-diagnostic] ')[1]);
  assert.equal(value.critical.length, 1);assert.equal(value.critical[0].error, 'net::ERR_NETWORK_CHANGED');
  assert.equal(value.critical[0].url, 'http://127.0.0.1/entry.jsx');
  assert.ok(!f.emitted[0].includes('private'));
  assert.ok(!value.recent.some(event => event.kind === 'requestfailed'));
  await f.diagnostics.close();
});

test('a navigation racing with capture cannot persist a remote DOM or screenshot', async t => {
  const f = setup(t);await f.browser.newPage();
  f.page.evaluate = async () => ({ url: 'https://example.invalid/account', html: 'remote-private' });
  await f.page.close();await f.diagnostics.close();
  assert.ok(!f.order.includes('screenshot'));
  assert.ok(f.files().every(file => !file.name.endsWith('.dom.txt') && !file.name.endsWith('.jpg') && !file.data.includes('remote-private')));
});

test('a same-origin navigation racing the screenshot cannot persist the image', async t => {
  // The loopback checks cover only the snapshot document: navigating to
  // another same-origin loopback document between the snapshot and the
  // screenshot resolving passes both of them, and without the capture-id
  // fence the image of the new document would be persisted and uploaded
  // (review P2). The fence must skip the image while the DOM artifact from
  // the validated snapshot is retained.
  const f = setup(t);const page = await f.browser.newPage();
  page.liveCaptureId = null;
  await page.close('original-argument');
  await f.diagnostics.close();
  assert.ok(f.order.includes('screenshot'), 'the screenshot itself still runs');
  const skipped = f.files().filter(x => x.name === 'events.ndjson').flatMap(x => x.data.trim().split('\n').map(JSON.parse)).find(x => x.kind === 'screenshot-skipped');
  assert.equal(skipped.reason, 'document changed since snapshot');
  assert.ok(f.files().every(x => !x.name.endsWith('.jpg')), 'no image may persist');
  assert.ok(f.files().some(x => x.name.endsWith('.dom.txt')), 'the validated snapshot DOM is kept');
});

test('a stalled DOM capture still emits the triggering module error', async t => {
  const f = setup(t);const page = await f.browser.newPage();
  page.emit('pageerror', new Error('controlled failed module token=canaryvalue'));
  page.evaluate = () => new Promise(() => {});page.waitError = new Error('original wait failure');
  await assert.rejects(page.waitForSelector('#ready'), error => error === page.waitError);
  const value = JSON.parse(f.emitted[0].split('[browser-fixture-diagnostic] ')[1]);
  assert.equal(value.snapshot, 'unavailable');assert.equal(value.critical[0].kind, 'pageerror');
  assert.match(value.critical[0].text, /controlled failed module/);assert.ok(!f.emitted[0].includes('canaryvalue'));
  await f.diagnostics.close();
});

// Runs the real snapshotDocument body against a minimal document stub: the
// fake Page.evaluate in setup() fabricates the returned metadata and never
// evaluates this function body, so the stamp/return contract needs its own
// coverage (review follow-up P2).
function runSnapshotDocument(maskForScreenshot, documentStub) {
  const previous = ['document', 'location', 'NodeFilter'].map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]);
  Object.defineProperty(globalThis, 'document', { configurable: true, value: documentStub });
  Object.defineProperty(globalThis, 'location', { configurable: true, value: { hostname: '127.0.0.1', protocol: 'http:', href: 'http://127.0.0.1/fixture' } });
  Object.defineProperty(globalThis, 'NodeFilter', { configurable: true, value: { SHOW_TEXT: 4 } });
  try {
    return snapshotDocument({ maxCharacters: 64, secretPattern: '', maskForScreenshot });
  } finally {
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  }
}

function minimalDocumentStub({ onSetAttribute }) {
  const clone = { attributes: [], querySelectorAll: () => [], matches: () => false, outerHTML: '<body></body>' };
  return {
    documentElement: { cloneNode: () => clone, setAttribute: onSetAttribute },
    head: { appendChild: () => {} },
    body: { querySelectorAll: () => ({ length: 0 }) },
    createElement: () => ({ textContent: '' }),
    createTreeWalker: () => ({ nextNode: () => null }),
    scripts: [],
  };
}

test('the screenshot path stamps the live document and returns the matching id', () => {
  const stamps = [];
  const document = minimalDocumentStub({ onSetAttribute: (name, value) => stamps.push([name, value]) });
  const snapshot = runSnapshotDocument(true, document);
  assert.equal(typeof snapshot.captureId, 'string', 'the screenshot path must return a capture id');
  assert.deepEqual(stamps.map(([name]) => name), ['data-pinvou-capture']);
  assert.equal(stamps[0][1], snapshot.captureId, 'the stamped attribute must equal the returned id');
});

test('rejected-wait snapshots return no id and never stamp the page', () => {
  const document = minimalDocumentStub({ onSetAttribute: () => { throw new Error('must not stamp outside the masking path'); } });
  const snapshot = runSnapshotDocument(false, document);
  assert.equal(snapshot.captureId, null);
});

test('the document-side origin check runs before accessing or masking a remote document', () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'location');
  Object.defineProperty(globalThis, 'location', { configurable: true, value: { hostname: 'example.invalid', protocol: 'https:' } });
  try { assert.equal(snapshotDocument({ maxCharacters: 100, secretPattern: '' }), null); }
  finally {
    if (previous) Object.defineProperty(globalThis, 'location', previous);
    else delete globalThis.location;
  }
});

function shouldSkipRealBrowserProbe({ chromeAvailable, githubActions }) {
  return !chromeAvailable && !githubActions;
}

test('real-browser probe skips only outside GitHub Actions when Chrome is missing', () => {
  assert.equal(shouldSkipRealBrowserProbe({ chromeAvailable: false, githubActions: true }), false);
  assert.equal(shouldSkipRealBrowserProbe({ chromeAvailable: false, githubActions: false }), true);
  assert.equal(shouldSkipRealBrowserProbe({ chromeAvailable: true, githubActions: true }), false);
  assert.equal(shouldSkipRealBrowserProbe({ chromeAvailable: true, githubActions: false }), false);
});

test('copyBrowserDiagnosticsToLedger allocates fresh slots and preserves every file byte-identically', t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'browser-diagnostics-copy-test-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }));
  const source = path.join(root, 'source'), target = path.join(root, 'target');
  fs.mkdirSync(path.join(source, 'browser-diagnostics', 'browser-1'), { recursive: true });
  fs.mkdirSync(path.join(source, 'browser-diagnostics', 'browser-2'), { recursive: true });
  fs.mkdirSync(path.join(source, 'browser-diagnostics', 'not-browser-dir'), { recursive: true });
  fs.mkdirSync(path.join(source, 'browser-diagnostics', 'browser-3'), { recursive: true });
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-1', 'summary.txt'), '{"bytes":10}\n');
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-1', 'events.ndjson'), '{"kind":"pageerror"}\n');
  const image = Buffer.from([0xff, 0xd8, 0x00, 0xff, 0xd9]);
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-1', 'page-1.jpg'), image);
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-1', 'page-1.dom.txt'), '<body>dom</body>');
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'browser-2', 'summary.txt'), '{"bytes":20}\n');
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'not-browser-dir', 'summary.txt'), 'must not be copied');
  fs.writeFileSync(path.join(source, 'browser-diagnostics', 'omitted-99.txt'), 'root omission notice');

  fs.mkdirSync(path.join(target, 'browser-diagnostics', 'browser-0'), { recursive: true });
  fs.writeFileSync(path.join(target, 'browser-diagnostics', 'browser-0', 'summary.txt'), 'sentinel-0');
  fs.mkdirSync(path.join(target, 'browser-diagnostics', 'browser-1'), { recursive: true });
  fs.writeFileSync(path.join(target, 'browser-diagnostics', 'browser-1', 'summary.txt'), 'sentinel-1');

  const copied = copyBrowserDiagnosticsToLedger(source, target);
  assert.equal(copied.length, 2);
  assert.equal(fs.readFileSync(path.join(target, 'browser-diagnostics', 'browser-0', 'summary.txt'), 'utf8'), 'sentinel-0');
  assert.equal(fs.readFileSync(path.join(target, 'browser-diagnostics', 'browser-1', 'summary.txt'), 'utf8'), 'sentinel-1');
  assert.ok(copied.every(dir => !['browser-0', 'browser-1'].includes(path.basename(dir))));

  assert.deepEqual(new Set(fs.readdirSync(path.join(target, 'browser-diagnostics'))), new Set(['browser-0', 'browser-1', path.basename(copied[0]), path.basename(copied[1])]));
  assert.ok(fs.statSync(copied[0]).mode & 0o700);

  const withImage = copied.find(dir => fs.existsSync(path.join(dir, 'page-1.jpg')));
  assert.ok(withImage);
  assert.deepEqual(fs.readFileSync(path.join(withImage, 'page-1.jpg')), image);
  assert.equal(fs.readFileSync(path.join(withImage, 'summary.txt'), 'utf8'), '{"bytes":10}\n');
  assert.equal(fs.readFileSync(path.join(withImage, 'events.ndjson'), 'utf8'), '{"kind":"pageerror"}\n');
  assert.equal(fs.readFileSync(path.join(withImage, 'page-1.dom.txt'), 'utf8'), '<body>dom</body>');
  const other = copied.find(dir => dir !== withImage);
  assert.deepEqual(fs.readdirSync(other), ['summary.txt']);
  assert.equal(fs.readFileSync(path.join(other, 'summary.txt'), 'utf8'), '{"bytes":20}\n');

  const emptySource = path.join(root, 'empty-source');
  fs.mkdirSync(emptySource);
  assert.deepEqual(copyBrowserDiagnosticsToLedger(emptySource, target), []);
});

const chrome = findBrowserExecutable();
const requireChrome = process.env.GITHUB_ACTIONS === 'true';

test('real browser evidence survives a failing assertion and preserves success and cleanup', { skip: shouldSkipRealBrowserProbe({ chromeAvailable: Boolean(chrome), githubActions: requireChrome }) ? 'Chrome unavailable: set CHROME to a browser executable to run the real-browser diagnostic probe' : false, timeout: 120_000 }, t => {
  assert.ok(chrome, 'Chrome executable must be discoverable in GitHub Actions CI');
  const f = setup(t);
  const probe = fileURLToPath(new URL('./helpers/browser-diagnostics-probe.mjs', import.meta.url));
  // One launch: the deliberate primary failure and the success scenario share a
  // single browser, so this leg cannot dominate the suite's wall time.
  const result = spawnSync(process.execPath, [probe], {
    env: { ...process.env, CHROME: chrome, PINVOU_CI_RESOURCE_LEDGER: f.ledger, DIAGNOSTIC_PROBE_FAIL: '1,0' },
    encoding: 'utf8', timeout: 45_000,
  });
  assert.equal(result.error, undefined);
  assert.equal(result.status, 27, result.stderr);
  assert.match(result.stderr, /controlled primary assertion/);
  const report = JSON.parse(result.stdout.trim().split('\n').pop());
  assert.deepEqual(report.scenarios, { 1: 'controlled primary failure', 0: 'success' });
  assert.equal(report.teardownFailures, 0);
  const files = f.files();
  const events = files.filter(x => x.name === 'events.ndjson').flatMap(x => x.data.trim().split('\n').map(JSON.parse));
  for (const kind of ['console', 'pageerror', 'http-error', 'requestfailed', 'page-state']) assert.ok(events.some(x => x.kind === kind), kind);
  const dom = files.filter(x => x.name.endsWith('.dom.txt')).map(x => x.data).join('');
  assert.match(dom, /controlled fixture DOM/);
  for (const value of ['input-private', 'textarea-private', 'marked-private', 'query-private', 'console-private', 'request-private']) {
    assert.ok(!files.filter(x => !x.name.endsWith('.jpg')).map(x => x.data).join('').includes(value), value);
  }
  assert.ok(files.some(x => x.name.endsWith('.jpg') && x.data.length > 100));
  const receipts = fs.readdirSync(f.ledger).filter(name => name.endsWith('.json')).map(name => JSON.parse(fs.readFileSync(path.join(f.ledger, name))));
  assert.ok(receipts.some(x => x.kind === 'browser'));
  assert.ok(receipts.some(x => x.kind === 'http'));
  assert.ok(receipts.every(x => x.state === 'released'), JSON.stringify(receipts));

  const ambientLedger = process.env.PINVOU_CI_RESOURCE_LEDGER;
  if (typeof ambientLedger === 'string' && ambientLedger.trim() !== '' && path.resolve(ambientLedger) !== path.resolve(f.ledger)) {
    const copied = copyBrowserDiagnosticsToLedger(f.ledger, ambientLedger);
    assert.ok(copied.length > 0, `probe diagnostics must be preserved into ambient ledger ${ambientLedger}`);
    for (const directory of copied) {
      const names = fs.readdirSync(directory);
      assert.ok(names.includes('summary.txt') || names.includes('events.ndjson'), `preserved diagnostics must include summary or events in ${directory}`);
      assert.ok(names.some(name => name.endsWith('.dom.txt')), `preserved diagnostics must include DOM snapshots in ${directory}`);
    }
  }
});

test('probe teardown legs all run and report a failure without masking a primary code', async () => {
  const order = [];
  const failures = await closeTeardownLegs([
    async () => { order.push('browser'); throw new Error('controlled close failure'); },
    async () => { order.push('scope'); },
  ], { onFailure: () => { order.push('reported'); } });
  // The scope leg still runs after the browser leg rejects.
  assert.deepEqual(order, ['browser', 'reported', 'scope']);
  assert.equal(failures.length, 1);
  assert.match(failures[0].message, /controlled close failure/);
});

test('the probe delegates its teardown to the independent-leg helper', () => {
  const source = fs.readFileSync(fileURLToPath(new URL('./helpers/browser-diagnostics-probe.mjs', import.meta.url)), 'utf8');
  assert.match(source, /closeTeardownLegs\(\[/u);
  assert.doesNotMatch(source, /await fixtureScope\.close\(\)/u);
  assert.doesNotMatch(source, /await browser\?\.close\(\)/u);
});

test('an exhausted diagnostic ledger reports the omission instead of failing silently', async t => {
  const lines = [];
  const write = process.stderr.write;
  process.stderr.write = chunk => { lines.push(String(chunk)); return true; };
  let f;
  try {
    // observeBrowser reports the exhausted ledger while it is constructed.
    f = setup(t, { limits: { ...limits, browsers: 0 } });
    await f.browser.newPage(); await f.diagnostics.close();
  } finally { process.stderr.write = write; }
  assert.match(lines.join(''), /browser diagnostic ledger exhausted or unusable/u);
  const root = path.join(f.ledger, 'browser-diagnostics');
  const notices = fs.readdirSync(root).filter(name => name.startsWith('omitted-'));
  assert.equal(notices.length, 1);
  assert.match(fs.readFileSync(path.join(root, notices[0]), 'utf8'), /all browser diagnostics/u);
});
