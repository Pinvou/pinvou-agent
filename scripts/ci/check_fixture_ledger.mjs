#!/usr/bin/env node

import fs from 'node:fs';
import path from 'node:path';

function parseArgs(argv) {
  if (argv[0] === 'after-test' || argv[0] === 'after-smoke') return argv[0];
  const modeArg = argv.find((arg) => arg.startsWith('--mode='));
  if (modeArg) return modeArg.slice('--mode='.length);
  return null;
}

const mode = parseArgs(process.argv.slice(2));
const failures = [];
const fail = (message) => failures.push(message);

const isPlainObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);

function lstatOrNull(target) {
  try {
    return fs.lstatSync(target);
  } catch {
    return null;
  }
}

function isRegularNonSymlinkFile(target) {
  const info = lstatOrNull(target);
  return Boolean(info && info.isFile() && !info.isSymbolicLink());
}

function checkDirectoryPaths() {
  const ledger = process.env.PINVOU_CI_RESOURCE_LEDGER || '';
  const fixtureRoot = process.env.PINVOU_CI_FIXTURE_ROOT || '';
  const expectedLedger = process.env.EXPECTED_PINVOU_CI_RESOURCE_LEDGER || '';
  const expectedFixtureRoot = process.env.EXPECTED_PINVOU_CI_FIXTURE_ROOT || '';

  for (const [name, value] of [
    ['PINVOU_CI_RESOURCE_LEDGER', ledger],
    ['PINVOU_CI_FIXTURE_ROOT', fixtureRoot],
    ['EXPECTED_PINVOU_CI_RESOURCE_LEDGER', expectedLedger],
    ['EXPECTED_PINVOU_CI_FIXTURE_ROOT', expectedFixtureRoot],
  ]) {
    if (!value || !path.isAbsolute(value)) {
      fail(`${name} must be set to a non-empty absolute path (got ${JSON.stringify(value)})`);
    }
  }
  if (ledger !== expectedLedger) {
    fail(`PINVOU_CI_RESOURCE_LEDGER (${ledger}) does not match expected ledger (${expectedLedger})`);
  }
  if (fixtureRoot !== expectedFixtureRoot) {
    fail(`PINVOU_CI_FIXTURE_ROOT (${fixtureRoot}) does not match expected fixture root (${expectedFixtureRoot})`);
  }
  if (ledger === fixtureRoot) {
    fail('PINVOU_CI_RESOURCE_LEDGER and PINVOU_CI_FIXTURE_ROOT must be distinct directories');
  }
  if (failures.length > 0) return null;

  for (const [label, directory] of [['fixture receipt ledger', ledger], ['fixture root', fixtureRoot]]) {
    const info = lstatOrNull(directory);
    if (!info || !info.isDirectory() || info.isSymbolicLink()) {
      fail(`${label} is not an existing plain directory: ${directory}`);
    }
  }
  if (failures.length > 0) return null;
  return { ledger, fixtureRoot };
}

function checkLedgerReceipts(ledger) {
  const entries = fs.readdirSync(ledger, { withFileTypes: true });
  for (const entry of entries) {
    if (entry.isSymbolicLink()) {
      fail(`fixture receipt ledger root contains a symbolic link entry: ${entry.name}`);
    }
  }
  const receiptNames = entries
    .filter((entry) => entry.isFile() && !entry.isSymbolicLink() && entry.name.endsWith('.json'))
    .map((entry) => entry.name)
    .sort();
  if (receiptNames.length === 0) {
    fail(`fixture receipt ledger at ${ledger} holds no top-level *.json receipts`);
    return { receipts: 0 };
  }
  for (const name of receiptNames) {
    let receipt;
    try {
      receipt = JSON.parse(fs.readFileSync(path.join(ledger, name), 'utf8'));
    } catch (error) {
      fail(`fixture receipt ${name} is not valid JSON: ${error.message}`);
      continue;
    }
    if (!isPlainObject(receipt)) {
      fail(`fixture receipt ${name} is not a JSON object`);
      continue;
    }
    if (receipt.schema !== 1) {
      fail(`fixture receipt ${name} has unexpected schema ${JSON.stringify(receipt.schema)} (expected 1)`);
    }
    if (receipt.state !== 'released') {
      const state = typeof receipt.state === 'string' ? receipt.state : '<missing>';
      fail(`fixture receipt ${name} has non-released state '${state}' (expected 'released')`);
    }
  }
  return { receipts: receiptNames.length };
}

function checkFixtureRootEmpty(fixtureRoot) {
  const leftovers = fs.readdirSync(fixtureRoot).sort();
  if (leftovers.length > 0) {
    fail(`fixture root ${fixtureRoot} still contains leftover entries: ${leftovers.join(', ')}`);
  }
}

function checkEventsNdjson(directory) {
  const target = path.join(directory, 'events.ndjson');
  if (!isRegularNonSymlinkFile(target)) return false;
  const lines = fs.readFileSync(target, 'utf8').split('\n').filter((line) => line.trim() !== '');
  if (lines.length === 0) return false;
  for (const line of lines) {
    try {
      if (!isPlainObject(JSON.parse(line))) return false;
    } catch {
      return false;
    }
  }
  return true;
}

function checkDomSnapshot(directory) {
  return fs.readdirSync(directory, { withFileTypes: true }).some((entry) => {
    if (!entry.isFile() || entry.isSymbolicLink() || !entry.name.endsWith('.dom.txt')) return false;
    const info = lstatOrNull(path.join(directory, entry.name));
    return Boolean(info && info.size > 0);
  });
}

function evaluateBrowserDirectory(directoryPath) {
  const errors = [];
  const summaryPath = path.join(directoryPath, 'summary.txt');
  if (!isRegularNonSymlinkFile(summaryPath)) {
    errors.push('summary.txt is missing or not a regular file');
  } else {
    let summary;
    try {
      summary = JSON.parse(fs.readFileSync(summaryPath, 'utf8'));
    } catch (error) {
      errors.push(`summary.txt is not valid JSON: ${error.message}`);
    }
    if (summary !== undefined) {
      if (!isPlainObject(summary) || typeof summary.events !== 'number' || !Number.isFinite(summary.events) || summary.events <= 0) {
        errors.push(`summary.txt must be a JSON object with numeric events > 0 (got ${JSON.stringify(isPlainObject(summary) ? summary.events : null)})`);
      }
    }
  }
  if (!checkEventsNdjson(directoryPath) && !checkDomSnapshot(directoryPath)) {
    errors.push('has neither non-empty parseable events.ndjson records nor a non-empty .dom.txt snapshot');
  }
  return errors;
}

function checkBrowserDiagnostics(ledger, currentMode) {
  const diagnosticsRoot = path.join(ledger, 'browser-diagnostics');
  const rootInfo = lstatOrNull(diagnosticsRoot);
  if (!rootInfo) {
    if (currentMode === 'after-smoke') {
      fail(`no browser-diagnostics/browser-* directories at ${diagnosticsRoot}; browser smokes produced no browser diagnostics`);
    }
    return { browserDirs: 0, validDirs: 0 };
  }
  if (!rootInfo.isDirectory() || rootInfo.isSymbolicLink()) {
    fail(`browser-diagnostics path is not a plain directory: ${diagnosticsRoot}`);
    return { browserDirs: 0, validDirs: 0 };
  }
  const browserDirs = fs.readdirSync(diagnosticsRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory() && !entry.isSymbolicLink() && entry.name.startsWith('browser-'))
    .map((entry) => entry.name)
    .sort();

  const results = browserDirs.map((name) => ({
    name,
    errors: evaluateBrowserDirectory(path.join(diagnosticsRoot, name)),
  }));
  const validDirs = results.filter((result) => result.errors.length === 0);

  if (currentMode === 'after-test') {
    for (const result of results) {
      for (const error of result.errors) {
        fail(`browser diagnostic directory ${result.name}: ${error}`);
      }
    }
  } else if (browserDirs.length === 0) {
    fail(`browser-diagnostics at ${diagnosticsRoot} contains no browser-* directory after browser smokes`);
  } else if (validDirs.length === 0) {
    for (const result of results) {
      for (const error of result.errors) {
        fail(`post-smoke browser diagnostic directory ${result.name}: ${error}`);
      }
    }
  }
  return { browserDirs: browserDirs.length, validDirs: validDirs.length };
}

function main() {
  if (mode !== 'after-test' && mode !== 'after-smoke') {
    fail(`usage: check_fixture_ledger.mjs <after-test|after-smoke> (got ${JSON.stringify(process.argv.slice(2))})`);
  } else {
    const paths = checkDirectoryPaths();
    if (paths) {
      const { receipts } = checkLedgerReceipts(paths.ledger);
      checkFixtureRootEmpty(paths.fixtureRoot);
      const diagnostics = checkBrowserDiagnostics(paths.ledger, mode);
      if (failures.length === 0) {
        console.log(`fixture ledger gate (${mode}) OK: ${receipts} released receipts, empty fixture root, browser diagnostic dirs=${diagnostics.browserDirs} (valid=${diagnostics.validDirs})`);
      }
    }
  }
  if (failures.length > 0) {
    for (const message of failures) console.error(`::error::${message}`);
    process.exit(1);
  }
}

main();
