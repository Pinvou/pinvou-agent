import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';

// Round-6 review P2: the browser smoke scripts start an owned HTTP fixture
// (a registered receipt is filed immediately) before launching the browser.
// A launch rejection used to hit a catch that called process.exit(1) without
// closing the fixture scope, so the registered receipt survived and the CI
// ledger gate failed the job even when the runner's one retry released only
// its own receipts. The fix awaits fixtureScope.close() on the error path
// before returning the original failure code; a teardown that cannot confirm
// its resources must keep them blocking.

// The shared scope binds its ledger at module-load time, so the ledger env
// must be pinned before the first helper import in this file.
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-965-launch-fail-'));
process.env.PINVOU_CI_RESOURCE_LEDGER = path.join(root, 'ledger');
fs.mkdirSync(process.env.PINVOU_CI_RESOURCE_LEDGER);
process.env.PINVOU_CI_FIXTURE_ROOT = path.join(root, 'fixtures');
fs.mkdirSync(process.env.PINVOU_CI_FIXTURE_ROOT);
test.after(() => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 }));

const appRoot = path.dirname(fileURLToPath(import.meta.url));

function onlyReceiptState(ledger) {
  const names = fs.readdirSync(ledger).filter(name => name.endsWith('.json'));
  assert.equal(names.length, 1, `exactly one receipt expected, saw ${names.join(', ')}`);
  return JSON.parse(fs.readFileSync(path.join(ledger, names[0]), 'utf8')).state;
}

test('a launch failure after the http fixture started releases its receipt when the failure path closes the scope', async () => {
  const { ownServer } = await import('./helpers/owned-server.mjs');
  const { fixtureScope } = await import('./helpers/fixture-scope.mjs');
  const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER;

  const launchFailure = async () => {
    const server = ownServer(http.createServer(() => {}));
    await new Promise(resolve => { server.listen(0, '127.0.0.1', resolve); });
    assert.equal(onlyReceiptState(ledger), 'registered', 'the started fixture files a registered receipt');
    throw new Error('puppeteer.launch failed (controlled)');
  };
  await assert.rejects(launchFailure(), /puppeteer\.launch failed/u);

  // The fixed catch contract: await teardown before process.exit(1).
  await fixtureScope.close();

  assert.equal(onlyReceiptState(ledger), 'released',
    'a started-but-unused http fixture must be released by the failure path, not left registered to defeat the retry');
});

test('a genuinely unconfirmed teardown still files a blocking receipt', async t => {
  const { FixtureScope } = await import('./helpers/fixture-scope.mjs');
  const ledger = path.join(root, 'ledger-unconfirmed');
  fs.mkdirSync(ledger);
  const scope = new FixtureScope({ ledger });
  const closeError = new Error('controlled unconfirmable close');
  scope.register({
    kind: 'probe',
    id: 'wedged-http',
    close() { throw closeError; },
    verify: () => false,
  });
  // An unconfirmed close keeps its ID claim reserved by design; retire this
  // test's own claim file after the assertions so the shared claims root
  // stays clean (round-16 review P3).
  const claimsDirectory = path.join(os.tmpdir(), 'pinvou-fixture-claims',
    createHash('sha256').update(fs.realpathSync(ledger)).digest('hex'));
  const claimPath = path.join(claimsDirectory, `${createHash('sha256').update('wedged-http').digest('hex')}.claim`);
  t.after(() => {
    fs.rmSync(claimPath, { force: true });
    try { fs.rmdirSync(claimsDirectory); } catch { /* a sibling claim may still be live */ }
  });
  await assert.rejects(scope.close(), error => error.errors.includes(closeError));
  assert.equal(onlyReceiptState(ledger), 'unconfirmed',
    'an unconfirmable teardown must stay blocking for the ledger gate instead of masquerading as released');
});

test('every browser smoke script awaits fixture teardown on its failure path before the failure exit', () => {
  for (const script of ['settings_ui_smoke.js', 'ui_smoke.js', 'tool_store_smoke.js']) {
    const source = fs.readFileSync(path.join(appRoot, script), 'utf8');
    const tail = source.slice(source.lastIndexOf('})().catch('));
    assert.match(tail, /\}\)\(\)\.catch\(async/u,
      `${script} failure handler must be async so teardown can be awaited`);
    assert.match(tail, /await fixtureScope\.close\(\)/u,
      `${script} failure handler must await fixtureScope.close() before exiting`);
    const closeAt = tail.indexOf('await fixtureScope.close()');
    const exitAt = tail.lastIndexOf('process.exit(1)');
    assert.ok(closeAt !== -1 && exitAt !== -1 && closeAt < exitAt,
      `${script} must exit only after the failure-path teardown settled`);
  }
});
