// pet_asset_validation_gate.test.mjs
// 2026-12-01 corpus port follow-up (round-3 review M6): the corpus pinned only
// the npm wiring of `validate-pet-assets` (test_suite_contract), never the gate
// rules themselves — a weakened rule (e.g. a dropped dimension check) passed
// every node:test and the validator's own good-asset run. This suite feeds the
// validator a throwaway copy of the real asset tree with deliberately
// corrupted WebP dimensions and asserts the gate fails closed.
//
// Scope (round-4 review): the negative fixtures below pin the dimension gates
// reachable through the staged-tree seam — cover dimensions (both bounds),
// atlas width and height, the WebP header parse path, the pet.json
// cross-checks, and the unregistered-atlas scan. The manifest-shape and
// registry-loader checks read `src/features/pet/` files directly (no seam
// injects them), so they are NOT pinned against weakening here: the
// faithful-copy control only detects false positives on the good tree, not
// deleted checks. Wiring a second seam for them is a deliberate follow-up.
// Within the pet.json family the fixtures cover the displayName leg; the
// id/description/spriteVersionNumber/spritesheetPath/parse-failure legs and
// the `--release` mode legs remain unpinned. The scan's exemption of any
// file named cover.webp outside a registered cover slot (and of all
// non-.webp files) is also unpinned: only the exact .webp set comparison is
// gated, so a stray `newpet/cover.webp` rides through ungated (no consumer
// globs the tree; pet-registry.js imports exact paths).
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(here, '..');
const validatorPath = path.join(appRoot, 'scripts', 'validate-pet-assets.mjs');
const realAssetRoot = path.join(appRoot, 'src', 'assets', 'pet');

// Minimal RIFF/WEBP/VP8X container: the validator only parses the chunk
// headers (webpDimensions reads the VP8X canvas fields), so a synthetic
// header is enough to exercise the dimension gates without shipping image
// data.
function vp8xWebp(width, height) {
  const buffer = Buffer.alloc(30);
  buffer.write('RIFF', 0, 'ascii');
  buffer.writeUInt32LE(22, 4); // RIFF payload size = file size - 8
  buffer.write('WEBP', 8, 'ascii');
  buffer.write('VP8X', 12, 'ascii');
  buffer.writeUInt32LE(10, 16); // VP8X chunk payload size
  buffer.writeUInt8(0, 20); // flags: no exotic EXIF/XMP/alpha legs
  buffer.writeUIntLE(width - 1, 24, 3);
  buffer.writeUIntLE(height - 1, 27, 3);
  return buffer;
}

function stageAssetTree(t) {
  const base = process.env.PINVOU_CI_FIXTURE_ROOT || os.tmpdir();
  const root = fs.mkdtempSync(path.join(base, 'pinvou-pet-gate-'));
  t.after(() => {
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  });
  const assetRoot = path.join(root, 'pet');
  fs.cpSync(realAssetRoot, assetRoot, { recursive: true });
  return { root, assetRoot };
}

function runValidator(assetRoot) {
  return spawnSync(process.execPath, [validatorPath], {
    encoding: 'utf8',
    env: { ...process.env, PINVOU_PET_ASSET_ROOT: assetRoot },
  });
}

test('a faithful asset-tree copy still passes the gate (harness control)', (t) => {
  const { assetRoot } = stageAssetTree(t);
  const result = runValidator(assetRoot);
  assert.equal(result.status, 0, `faithful copy must pass: ${result.stderr}`);
  assert.match(result.stdout, /pet asset validation passed/);
});

test('a cover below the 192x208 spec must fail the gate', (t) => {
  const { assetRoot } = stageAssetTree(t);
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'cover.webp'), vp8xWebp(192, 207));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a short cover must fail closed');
  assert.match(result.stderr, /lingling cover must be 192x208, got 192x207/);
});

test('a cover above the 192x208 spec must fail the gate too', (t) => {
  const { assetRoot } = stageAssetTree(t);
  fs.writeFileSync(path.join(assetRoot, 'langlang', 'cover.webp'), vp8xWebp(193, 208));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'an oversized cover must fail closed');
  assert.match(result.stderr, /langlang cover must be 192x208, got 193x208/);
});

test('an atlas off its spriteVersion layout must fail the gate', (t) => {
  const { assetRoot } = stageAssetTree(t);
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'spritesheet.webp'), vp8xWebp(1536, 100));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a wrong-layout atlas must fail closed');
  assert.match(result.stderr, /lingling v\d+ atlas must be 1536x\d+, got 1536x100/);
});

test('an atlas at the wrong width but right height must fail the gate', (t) => {
  // lingling is spriteVersion 1 → 9 rows → the height leg must PASS here so
  // this fixture isolates the width leg (dropping `dimensions.width === 1536`
  // from the validator turns this suite red, mutation-verified round-4).
  const { assetRoot } = stageAssetTree(t);
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'spritesheet.webp'), vp8xWebp(1535, 1872));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a narrow atlas must fail closed');
  assert.match(result.stderr, /lingling v\d+ atlas must be 1536x\d+, got 1535x1872/);
});

test('a cover with an unparsable WebP header must fail the gate', (t) => {
  const { assetRoot } = stageAssetTree(t);
  fs.writeFileSync(path.join(assetRoot, 'langlang', 'cover.webp'), Buffer.from('not-a-webp-at-all'));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a non-WebP cover must fail closed');
  assert.match(result.stderr, /langlang cover is invalid or missing: invalid WebP RIFF header/);
});

test('a pet.json that disagrees with the manifest must fail the gate', (t) => {
  const { assetRoot } = stageAssetTree(t);
  const packagePath = path.join(assetRoot, 'ace-taffy', 'pet.json');
  const packageManifest = JSON.parse(fs.readFileSync(packagePath, 'utf8'));
  packageManifest.displayName = 'Tampered Name';
  fs.writeFileSync(packagePath, `${JSON.stringify(packageManifest, null, 2)}\n`);
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a tampered pet.json must fail closed');
  assert.match(result.stderr, /ace-taffy pet\.json displayName must match the manifest/);
});

test('an unregistered stray atlas must fail the gate scan', (t) => {
  const { assetRoot } = stageAssetTree(t);
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'stray-atlas.webp'), vp8xWebp(1536, 1872));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a stray atlas file must fail closed');
  assert.match(result.stderr, /unregistered atlas files found or registered atlases missing/);
  assert.match(result.stderr, /lingling\/stray-atlas\.webp/);
});

test('a deleted registered atlas must fail the gate scan', (t) => {
  // The exact-set comparison has two legs (stray files found / registered
  // files missing); only the stray leg was exercised above. Deleting a
  // registered atlas exercises the missing leg, so relaxing the comparison
  // to a subset check turns this fixture red.
  const { assetRoot } = stageAssetTree(t);
  fs.rmSync(path.join(assetRoot, 'langlang', 'spritesheet.webp'));
  const result = runValidator(assetRoot);
  assert.equal(result.status, 1, 'a missing registered atlas must fail closed');
  assert.match(result.stderr, /unregistered atlas files found or registered atlases missing/);
  assert.match(result.stderr, /langlang\/spritesheet\.webp/);
});
