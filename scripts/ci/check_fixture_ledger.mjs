#!/usr/bin/env node

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { selectFrontendSmokes } from '../select-frontend-smokes.mjs';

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
      if (!isPlainObject(summary) || typeof summary.events !== 'number' || !Number.isFinite(summary.events) || summary.events < 0) {
        errors.push(`summary.txt must be a JSON object with numeric events >= 0 (got ${JSON.stringify(isPlainObject(summary) ? summary.events : null)})`);
      }
    }
  }
  if (!checkEventsNdjson(directoryPath) && !checkDomSnapshot(directoryPath)) {
    errors.push('has neither non-empty parseable events.ndjson records nor a non-empty .dom.txt snapshot');
  }
  return errors;
}

const scriptDirectory = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(scriptDirectory, '..', '..');
const appRoot = path.join(repoRoot, 'pinvou3-app');
const WRAPPER_MARKER = /puppeteer-fixture|\blaunchBrowser\b|\bobserveBrowser\b/u;

function npmScriptFiles(command, packageScripts, visited = new Set()) {
  const files = new Set();
  for (const match of command.matchAll(/npm\s+run\s+([a-zA-Z0-9:_-]+)/gu)) {
    const name = match[1];
    if (visited.has(name)) continue;
    visited.add(name);
    if (typeof packageScripts[name] === 'string') {
      for (const file of npmScriptFiles(packageScripts[name], packageScripts, visited)) files.add(file);
    }
  }
  for (const match of command.matchAll(/[a-zA-Z0-9_./-]+\.(?:mjs|cjs|js)/gu)) {
    files.add(path.resolve(appRoot, match[0]));
  }
  return files;
}

function isWrappedSmoke(item, packageJson) {
  let files;
  if (item.kind === 'npm') {
    const command = packageJson.scripts?.[item.target];
    if (typeof command !== 'string') return false;
    files = npmScriptFiles(command, packageJson.scripts);
  } else if (item.kind === 'node') {
    files = new Set([path.resolve(appRoot, item.target)]);
  } else {
    return false;
  }
  for (const file of files) {
    try {
      if (WRAPPER_MARKER.test(fs.readFileSync(file, 'utf8'))) return true;
    } catch {
      // Missing or unreadable smoke sources are surfaced by the smoke runner itself.
    }
  }
  return false;
}

function selectedSmokeCoverage() {
  const baseSha = process.env.BASE_SHA || '';
  const headSha = process.env.HEAD_SHA || '';
  if (!baseSha || !headSha) {
    return { error: 'BASE_SHA and HEAD_SHA must be set after browser smokes to compute the selected smoke set' };
  }
  let paths;
  const injectedDiff = process.env.PINVOU_CI_GATE_DIFF_PATHS;
  if (typeof injectedDiff === 'string' && injectedDiff.trim() !== '') {
    // Test injection: consume the diff paths directly instead of shelling out
    // to git. CI never sets this variable, so production always computes the
    // real base..head diff below. Without it, a native Windows test process
    // cannot use an extensionless POSIX `git` shim placed on PATH (Node skips
    // it and runs the installed Git, which cannot resolve the synthetic
    // revisions a sandbox would pass as BASE_SHA/HEAD_SHA).
    paths = injectedDiff.split(/\r?\n/u).map((line) => line.trim()).filter(Boolean);
  } else {
    let diffOutput;
    try {
      diffOutput = execFileSync('git', ['diff', '--name-only', baseSha, headSha], {
        cwd: repoRoot,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
      });
    } catch (error) {
      return { error: `failed to compute diff ${baseSha}..${headSha} for smoke selection: ${error.message}` };
    }
    paths = diffOutput.split(/\r?\n/u).map((line) => line.trim()).filter(Boolean);
  }
  const selected = selectFrontendSmokes(paths);
  const packageJson = JSON.parse(fs.readFileSync(path.join(appRoot, 'package.json'), 'utf8'));
  const wrappedCount = selected.filter((item) => isWrappedSmoke(item, packageJson)).length;
  return { selectedCount: selected.length, wrappedCount };
}

const PHASE_SNAPSHOT_NAME = 'phase-after-test.json';

// Records the phase boundary between the unit-test job phase and the browser
// smoke phase: the after-test gate run (which always precedes the smoke steps
// in the workflow) writes the browser-* directory names that existed at that
// moment. Without this boundary the after-smoke gate cannot tell which bundles
// the smoke phase produced, and one complete unit-test bundle alone converts
// partial-only smoke evidence into warnings — contradicting the workflow
// requirement for real smoke browser diagnostics.
function writeAfterTestPhaseSnapshot(ledger) {
  const diagnosticsRoot = path.join(ledger, 'browser-diagnostics');
  const snapshotPath = path.join(diagnosticsRoot, PHASE_SNAPSHOT_NAME);
  try {
    fs.mkdirSync(diagnosticsRoot, { recursive: true });
    const directories = fs.readdirSync(diagnosticsRoot, { withFileTypes: true })
      .filter((entry) => entry.isDirectory() && !entry.isSymbolicLink() && entry.name.startsWith('browser-'))
      .map((entry) => entry.name)
      .sort();
    fs.writeFileSync(snapshotPath, `${JSON.stringify({ schema: 1, phase: 'after-test', directories }, null, 2)}\n`);
  } catch (error) {
    fail(`failed to record the after-test phase snapshot at ${snapshotPath}: ${error.message}`);
  }
}

function readAfterTestPhaseSnapshot(diagnosticsRoot) {
  const snapshotPath = path.join(diagnosticsRoot, PHASE_SNAPSHOT_NAME);
  const info = lstatOrNull(snapshotPath);
  if (!info) return { present: false };
  if (!info.isFile() || info.isSymbolicLink()) {
    return { present: true, error: `${PHASE_SNAPSHOT_NAME} is not a regular file` };
  }
  try {
    const snapshot = JSON.parse(fs.readFileSync(snapshotPath, 'utf8'));
    if (!isPlainObject(snapshot) || snapshot.schema !== 1 || snapshot.phase !== 'after-test'
      || !Array.isArray(snapshot.directories)
      || snapshot.directories.some((name) => typeof name !== 'string')) {
      return { present: true, error: `${PHASE_SNAPSHOT_NAME} does not match the expected schema` };
    }
    return { present: true, directories: snapshot.directories };
  } catch (error) {
    return { present: true, error: `${PHASE_SNAPSHOT_NAME} is not valid JSON: ${error.message}` };
  }
}

function checkBrowserDiagnostics(ledger, currentMode, requireSmokeEvidence) {
  const diagnosticsRoot = path.join(ledger, 'browser-diagnostics');
  const rootInfo = lstatOrNull(diagnosticsRoot);
  if (!rootInfo) {
    if (currentMode === 'after-smoke' && requireSmokeEvidence) {
      fail(`no browser-diagnostics/browser-* directories at ${diagnosticsRoot}; selected browser smokes include wrapped smokes that must produce browser diagnostics`);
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
  const postSmokeEvidenceRequired = currentMode === 'after-smoke' && requireSmokeEvidence;

  // Split the accumulated bundles at the recorded after-test phase boundary:
  // only bundles the smoke phase produced can satisfy the smoke evidence
  // requirement. When the boundary is unreadable (direct gate invocation, or
  // a runner that skipped the after-test gate) this branch fails closed:
  // judging every accumulated bundle as smoke-phase would let a stale
  // complete unit-test bundle satisfy the smoke evidence requirement. Jobs
  // whose selected smokes need no browser evidence never enter the branch
  // and stay permissive.
  let smokePhaseResults = results;
  if (postSmokeEvidenceRequired) {
    const phase = readAfterTestPhaseSnapshot(diagnosticsRoot);
    if (phase.present && phase.error) {
      fail(`cannot verify the smoke phase boundary at ${diagnosticsRoot}: ${phase.error}`);
      return { browserDirs: browserDirs.length, validDirs: 0 };
    }
    if (!phase.present) {
      fail(`phase snapshot missing; cannot scope smoke evidence at ${diagnosticsRoot}: ${PHASE_SNAPSHOT_NAME} is recorded by the after-test gate run and must exist before smoke evidence can be judged`);
      return { browserDirs: browserDirs.length, validDirs: 0 };
    }
    const unitNames = new Set(phase.directories);
    // Unit-phase bundles were already strictly validated by the after-test
    // gate run that recorded the snapshot. A bundle that has degraded
    // since then is evidence loss or tampering, never a retry artifact.
    for (const result of results) {
      if (!unitNames.has(result.name)) continue;
      for (const error of result.errors) {
        fail(`browser diagnostic directory ${result.name}: ${error}`);
      }
    }
    smokePhaseResults = results.filter((result) => !unitNames.has(result.name));
  }

  const validDirs = smokePhaseResults.filter((result) => result.errors.length === 0);

  if (postSmokeEvidenceRequired && smokePhaseResults.length === 0) {
    fail(`browser-diagnostics at ${diagnosticsRoot} contains no browser-* directory from the smoke phase after wrapped browser smokes`);
  }
  for (const result of results) {
    if (postSmokeEvidenceRequired && !smokePhaseResults.includes(result)) continue;
    for (const error of result.errors) {
      if (postSmokeEvidenceRequired && validDirs.length > 0) {
        // Completeness is required for the attempt that satisfied the smoke
        // check (>=1 complete smoke-phase bundle), not for every accumulated
        // bundle: the smoke runner retries each failing smoke once, and the
        // first attempt can legitimately stop before any diagnostic event was
        // captured (e.g. a browser disconnect takes the skip-capture close
        // path and finish() still files a summary-only directory that is
        // never removed). A successful retry must not be failed by that
        // earlier partial bundle; it stays on disk, in the uploaded artifact,
        // and visible here for investigation. With zero valid smoke-phase
        // bundles every per-directory error stays a hard failure so the
        // missing evidence is explained, and receipt/fixture-root failures
        // are unaffected.
        console.warn(`::warning::partial earlier browser diagnostic directory kept for investigation (a later complete bundle satisfied the smoke evidence gate): ${result.name}: ${error}`);
      } else {
        fail(`browser diagnostic directory ${result.name}: ${error}`);
      }
    }
  }
  if (postSmokeEvidenceRequired && validDirs.length === 0) {
    fail(`post-smoke browser diagnostics at ${diagnosticsRoot} contain no valid browser-* evidence`);
  }
  return { browserDirs: browserDirs.length, validDirs: validDirs.length, smokePhaseDirs: smokePhaseResults.length };
}

function main() {
  if (mode !== 'after-test' && mode !== 'after-smoke') {
    fail(`usage: check_fixture_ledger.mjs <after-test|after-smoke> (got ${JSON.stringify(process.argv.slice(2))})`);
  } else {
    const paths = checkDirectoryPaths();
    if (paths) {
      const { receipts } = checkLedgerReceipts(paths.ledger);
      checkFixtureRootEmpty(paths.fixtureRoot);
      let requireSmokeEvidence = false;
      if (mode === 'after-smoke') {
        const coverage = selectedSmokeCoverage();
        if (coverage.error) {
          fail(coverage.error);
        } else {
          requireSmokeEvidence = coverage.wrappedCount > 0;
          console.log(`selected smoke set: ${coverage.selectedCount} total, ${coverage.wrappedCount} wrapped (evidence required: ${requireSmokeEvidence})`);
        }
      }
      const diagnostics = checkBrowserDiagnostics(paths.ledger, mode, requireSmokeEvidence);
      if (mode === 'after-test') writeAfterTestPhaseSnapshot(paths.ledger);
      if (failures.length === 0) {
        const smokePhase = diagnostics.smokePhaseDirs === undefined ? '' : ` of ${diagnostics.smokePhaseDirs} smoke-phase`;
        console.log(`fixture ledger gate (${mode}) OK: ${receipts} released receipts, empty fixture root, browser diagnostic dirs=${diagnostics.browserDirs} (valid=${diagnostics.validDirs}${smokePhase})`);
      }
    }
  }
  if (failures.length > 0) {
    for (const message of failures) console.error(`::error::${message}`);
    process.exit(1);
  }
}

main();
