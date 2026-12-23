// pet_asset_validation_gate.test.mjs
// 2026-12-01 corpus port follow-up (round-3 review M6): the corpus pinned only
// the npm wiring of `validate-pet-assets` (test_suite_contract), never the gate
// rules themselves — a weakened rule (e.g. a dropped dimension check) passed
// every node:test and the validator's own good-asset run. This suite feeds the
// validator a throwaway copy of the app root with deliberately corrupted
// assets and asserts the gate fails closed.
//
// How the tree is injected (round-7 review): the validator derives its app
// root from its own file location and reads NO environment variable. An
// earlier revision redirected it with `PINVOU_PET_ASSET_ROOT`, but this
// script is also the release asset gate (src-tauri/tauri.conf.json
// beforeBuildCommand runs it with --release), so an ambient variable could
// neutralise the gate that guards what ships. Each test therefore stages a
// COMPLETE app root — scripts/validate-pet-assets.mjs, src/features/pet/ and
// src/assets/pet/ — in a temp directory and runs the staged copy of the
// script. Zero production seam, and the manifest layer becomes reachable too.
//
// Scope: the negative fixtures below pin the cover dimension gate (both
// bounds), the atlas width and height legs, the WebP header parse path
// (RIFF/WEBP rejection, the VP8X canvas read, and the lossy `VP8 ` chunk read
// including its start-code check), the declared-container clamp (a trailing
// fake chunk past the declared RIFF payload is not parsed), the ENOENT legs
// (missing cover), the pet.json displayName cross-check, the
// unregistered-atlas scan (stray file, missing registered file, symlinked
// file, symlinked directory, non-regular entry, case-variant `*.WEBP`,
// webp-named directory), the VP8X canvas/payload cross-check (a crafted
// canvas that disagrees with the image chunk is refused; a matching canvas
// still passes), the
// manifest key-set/shape checks (scalar manifest and a `[null]` element both
// reach the formatted report), the manifest/registry symlink refusals
// (outside-tree targets render as the absolute forward-slash path, not the
// misleading `../../` crawl), the
// PET_LOADERS-missing-export formatted refusal, the release-mode placeholder
// leg, the function-replacer injection's `$`-sequence inertness (pinned
// behaviorally with a `$`-bearing manifest description), the fact that a
// corrupted tree fails both normal and `--release` mode regardless of the
// environment, and the refusal of symlinks anywhere along the path from the
// app root down to every read target (ancestors, pet directories, leaves,
// manifest and registry — inside- and outside-root targets alike, before
// any readFile happens).
// NOT pinned: the registry loader-key set, the manifest ID-set/ID-order legs,
// the pet.json id/description/spriteVersionNumber/spritesheetPath legs, the
// release atlas SHA-256 distinctness leg (covers are not hash-checked), and
// the scan's exemption of non-.webp files and of any file named cover.webp
// outside a registered cover slot (a stray `newpet/cover.webp` and a stray
// `notes.txt` still ride through; no consumer globs the tree,
// pet-registry.js imports exact paths). Also beyond this gate's claim:
// WebP container semantics beyond the dimensions/size legs below (VP8X flags
// such as alpha/animation, chunk ordering, ALPH sidecars), extra keys in
// pet.json, whether each registered loader's import path points at
// its OWN pet's assets (a cross-wired loader passes every leg here — the
// paths are hand-written imports in pet-registry.js), and the Windows-side
// filesystem semantics of the symlink and case legs: these Linux fixtures
// cannot observe the `\\`→`/` message normalization (Linux never emits
// backslashes) or the unprivileged-skip path; the suite also runs on the
// windows-codex-runtime-test CI leg, where those legs are live.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(here, '..');
const realAssetRoot = path.join(appRoot, 'src', 'assets', 'pet');

// Probe capabilities once per host, then skip by capability rather than by
// catching errors per fixture: the bottom guard compares the set of skipped
// test names against the exact count expected for those two capabilities
// (0 on a symlink+FIFO-capable host such as macOS), instead of a tautological
// upper bound equal to the maximum number of skippable tests.
const symlinkCapable = (() => {
  const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-symlink-probe-'));
  try {
    const target = path.join(probeDir, 'target');
    fs.writeFileSync(target, 'x');
    fs.symlinkSync(target, path.join(probeDir, 'link'), 'file');
    return true;
  } catch (error) {
    if (error.code === 'EPERM' || error.code === 'EACCES' || error.code === 'ENOTSUP') return false;
    throw error;
  } finally {
    fs.rmSync(probeDir, { recursive: true, force: true });
  }
})();

const fifoCapable = (() => {
  const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-fifo-probe-'));
  try {
    const probePath = path.join(probeDir, 'probe.fifo');
    if (spawnSync('mkfifo', [probePath]).status !== 0) return false;
    try {
      return fs.lstatSync(probePath).isFIFO();
    } catch {
      return false;
    }
  } finally {
    fs.rmSync(probeDir, { recursive: true, force: true });
  }
})();

const skippedTests = new Set();

function skipForSymlinkPrivilege(t) {
  if (symlinkCapable) return false;
  skippedTests.add(t.name);
  t.skip('runner without symlink privilege; the leg needs it to stage the fixture');
  return true;
}

function skipForFifoCapability(t) {
  if (fifoCapable) return false;
  skippedTests.add(t.name);
  t.skip('mkfifo cannot create a Node-visible FIFO on this host');
  return true;
}

function linkFixture(target, linkPath, type) {
  // Windows junctions do not require symlink privilege and Node's lstat
  // reports junctions as symbolic links; junction targets must be absolute.
  const linkType = type === 'dir' && process.platform === 'win32' ? 'junction' : type;
  fs.symlinkSync(target, linkPath, linkType);
}

// Minimal RIFF/WEBP/VP8X+VP8 container. The validator reads the VP8X canvas
// fields but refuses a VP8X-only file (no image payload — a header-valid
// stub with junk once passed the gate), so the fixture carries a minimal
// lossy `VP8 ` chunk with the same dimensions. The canvas fields stay
// authoritative for the dimension legs. `payload` overrides the image
// chunk's own dimensions so a canvas/payload mismatch fixture can be built
// (renderers honor the VP8X canvas, so the mismatch must be refused).
function vp8xWebp(width, height, { payload = {} } = {}) {
  const payloadWidth = payload.width ?? width;
  const payloadHeight = payload.height ?? height;
  const vp8x = Buffer.alloc(18);
  vp8x.write('VP8X', 0, 'ascii');
  vp8x.writeUInt32LE(10, 4); // VP8X chunk payload size
  vp8x.writeUInt8(0, 8); // flags: no exotic EXIF/XMP/alpha legs
  // Canvas dims at payload+4/+7 (3 bytes each), same offsets the validator reads.
  vp8x.writeUIntLE(width - 1, 12, 3);
  vp8x.writeUIntLE(height - 1, 15, 3);
  const vp8 = Buffer.alloc(18);
  vp8.write('VP8 ', 0, 'ascii');
  vp8.writeUInt32LE(10, 4); // VP8 chunk payload size
  vp8[8 + 3] = 0x9d; // start code, same layout vp8Webp pins below
  vp8[8 + 4] = 0x01;
  vp8[8 + 5] = 0x2a;
  vp8.writeUInt16LE(payloadWidth & 0x3fff, 8 + 6);
  vp8.writeUInt16LE(payloadHeight & 0x3fff, 8 + 8);
  const header = Buffer.alloc(12);
  header.write('RIFF', 0, 'ascii');
  // RIFF payload size = file size - 8 = the 4-byte 'WEBP' marker + both
  // chunks. (This used to write the chunk bytes alone, under-declaring by
  // 4: the pre-clamp walk never noticed because it walked to buffer.length,
  // and the declared-size walk now refuses the shape — real encoders always
  // declare the exact size, so the fixtures must too.)
  header.writeUInt32LE(4 + vp8x.length + vp8.length, 4);
  header.write('WEBP', 8, 'ascii');
  return Buffer.concat([header, vp8x, vp8]);
}

// The VP8X-only stub shape: declares extended canvas dimensions but carries
// no VP8/VP8L image payload. Used to pin the no-payload refusal (a
// header-valid stub with junk bytes once passed both modes).
function vp8xOnlyWebp(width, height) {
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

// Minimal RIFF/WEBP container with a lossy `VP8 ` chunk. No real asset in the
// tree reaches this branch (every cover is VP8X), so it is pinned only here:
// the 16-bit little-endian width/height at data+6/data+8 are masked to 14 bits
// and the 0x9d 0x01 0x2a start code at data+3..5 must be present.
function vp8Webp(width, height, { startCode = true } = {}) {
  const payload = Buffer.alloc(10);
  if (startCode) {
    payload[3] = 0x9d;
    payload[4] = 0x01;
    payload[5] = 0x2a;
  }
  payload.writeUInt16LE(width & 0x3fff, 6);
  payload.writeUInt16LE(height & 0x3fff, 8);
  const header = Buffer.alloc(12);
  header.write('RIFF', 0, 'ascii');
  header.writeUInt32LE(4 + 8 + payload.length, 4);
  header.write('WEBP', 8, 'ascii');
  const chunk = Buffer.alloc(8);
  chunk.write('VP8 ', 0, 'ascii');
  chunk.writeUInt32LE(payload.length, 4);
  return Buffer.concat([header, chunk, payload]);
}

// Minimal RIFF/WEBP container with a lossless `VP8L` chunk (round 10: the
// decode branch previously had NO fixture reaching it — the only VP8L-shaped
// fixture sat beyond a declared RIFF end, so a width/height swap or a dropped
// 0x2f signature check passed the whole suite). The dims are the 14-bit
// fields behind the 0x2f signature byte, the same layout the validator reads.
// `canvas` optionally wraps the chunk in a VP8X extended container to pin
// the canvas/payload cross-check on the lossless leg.
function vp8lWebp(width, height, { canvas = null } = {}) {
  const payload = Buffer.alloc(5);
  payload[0] = 0x2f; // lossless signature
  const bits = (height - 1) << 14 | (width - 1);
  payload.writeUInt32LE(bits, 1);
  const chunk = Buffer.alloc(8);
  chunk.write('VP8L', 0, 'ascii');
  chunk.writeUInt32LE(payload.length, 4);
  const header = Buffer.alloc(12);
  header.write('RIFF', 0, 'ascii');
  header.write('WEBP', 8, 'ascii');
  if (canvas) {
    const vp8x = Buffer.alloc(18);
    vp8x.write('VP8X', 0, 'ascii');
    vp8x.writeUInt32LE(10, 4);
    vp8x.writeUInt8(0, 8);
    vp8x.writeUIntLE(canvas.width - 1, 12, 3);
    vp8x.writeUIntLE(canvas.height - 1, 15, 3);
    header.writeUInt32LE(4 + vp8x.length + chunk.length + payload.length, 4);
    return Buffer.concat([header, vp8x, chunk, payload]);
  }
  header.writeUInt32LE(4 + chunk.length + payload.length, 4);
  return Buffer.concat([header, chunk, payload]);
}

// A full app root is staged rather than only the asset tree: the validator
// resolves its manifest, registry and asset paths from its own location, so
// staging the script alongside them is what makes every gate reachable
// without a production seam.
function stageAppRoot(t) {
  // Inline staging of a throwaway app root, modeled on the corpus PRs'
  // ownedDirectory() helper (the shared module arrives via the stacked
  // corpus PR and does not exist on this PR's own tree). This inline adds
  // what that helper deliberately lacks: the test-only PINVOU_CI_FIXTURE_ROOT
  // redirect. Not importing the shared module also keeps its process-level
  // beforeExit/SIGINT/SIGTERM handlers out of this plain node:test file.
  const base = process.env.PINVOU_CI_FIXTURE_ROOT || os.tmpdir();
  // The redirect is test-only and ambient-valued: create the base when a
  // developer points it at a not-yet-existing directory, so the failure is
  // not a bare ENOENT from inside mkdtempSync.
  fs.mkdirSync(base, { recursive: true });
  const root = fs.mkdtempSync(path.join(base, 'pinvou-pet-gate-'));
  t.after(() => {
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  });
  fs.mkdirSync(path.join(root, 'scripts'));
  fs.cpSync(
    path.join(appRoot, 'scripts', 'validate-pet-assets.mjs'),
    path.join(root, 'scripts', 'validate-pet-assets.mjs'),
  );
  fs.cpSync(
    path.join(appRoot, 'src', 'features', 'pet'),
    path.join(root, 'src', 'features', 'pet'),
    { recursive: true },
  );
  const assetRoot = path.join(root, 'src', 'assets', 'pet');
  fs.cpSync(realAssetRoot, assetRoot, { recursive: true });
  return { root, assetRoot, validatorPath: path.join(root, 'scripts', 'validate-pet-assets.mjs') };
}

function runValidator(staged, { args = [], env = {} } = {}) {
  // Bounded: node:test has no default per-test timeout, so an unbounded
  // spawn would hang the whole suite if the validator ever wedged. The
  // suite's slowest faithful run is well under a tenth of this bound.
  return spawnSync(process.execPath, [staged.validatorPath, ...args], {
    encoding: 'utf8',
    timeout: 120_000,
    env: { ...process.env, ...env },
  });
}

test('a faithful app-root copy still passes the gate (harness control)', (t) => {
  const staged = stageAppRoot(t);
  const result = runValidator(staged);
  assert.equal(result.status, 0, `faithful copy must pass: ${result.stderr}`);
  assert.match(result.stdout, /pet asset validation passed/);
});

test('a cover below the 192x208 spec must fail the gate', (t) => {
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'cover.webp'), vp8xWebp(192, 207));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a short cover must fail closed');
  assert.match(result.stderr, /lingling cover must be 192x208, got 192x207/);
});

test('a cover above the 192x208 spec must fail the gate too', (t) => {
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.writeFileSync(path.join(assetRoot, 'langlang', 'cover.webp'), vp8xWebp(193, 208));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'an oversized cover must fail closed');
  assert.match(result.stderr, /langlang cover must be 192x208, got 193x208/);
});

test('an atlas off its spriteVersion layout must fail the gate', (t) => {
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'spritesheet.webp'), vp8xWebp(1536, 100));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a wrong-layout atlas must fail closed');
  assert.match(result.stderr, /lingling v\d+ atlas must be 1536x\d+, got 1536x100/);
});

test('an atlas at the wrong width but right height must fail the gate', (t) => {
  // lingling is spriteVersion 1 → 9 rows → the height leg must PASS here so
  // this fixture isolates the width leg (dropping `dimensions.width === 1536`
  // from the validator turns this suite red, mutation-verified round-4).
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'spritesheet.webp'), vp8xWebp(1535, 1872));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a narrow atlas must fail closed');
  assert.match(result.stderr, /lingling v\d+ atlas must be 1536x\d+, got 1535x1872/);
});

test('a cover with an unparsable WebP header must fail the gate', (t) => {
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.writeFileSync(path.join(assetRoot, 'langlang', 'cover.webp'), Buffer.from('not-a-webp-at-all'));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a non-WebP cover must fail closed');
  assert.match(result.stderr, /langlang cover is invalid or missing: invalid WebP RIFF header/);
});

test('a header-valid WebP stub with no image payload must fail both modes', (t) => {
  // A VP8X chunk declaring the right canvas dimensions followed by junk once
  // passed normal AND release mode: the parser returned the canvas dims
  // without ever requiring an image payload chunk (probed round-5). The
  // no-payload refusal closes that; both modes are pinned because the
  // release gate is the one that ships.
  for (const args of [[], ['--release']]) {
    const staged = stageAppRoot(t);
    fs.writeFileSync(
      path.join(staged.assetRoot, 'langlang', 'cover.webp'),
      vp8xOnlyWebp(192, 208),
    );
    const result = runValidator(staged, { args });
    assert.equal(result.status, 1, `a VP8X-only stub must fail closed (args: ${args})`);
    assert.match(
      result.stderr,
      /langlang cover is invalid or missing: WebP declares extended dimensions but carries no VP8\/VP8L image payload/,
    );
  }
});

test('a WebP whose declared RIFF size exceeds the file must fail the gate', (t) => {
  // Truncated-download shape: the header and a payload chunk are present but
  // the RIFF declared size promises bytes that are not there.
  const staged = stageAppRoot(t);
  const truncated = vp8xWebp(192, 208);
  truncated.writeUInt32LE(truncated.length, 4); // declared payload > actual
  fs.writeFileSync(path.join(staged.assetRoot, 'langlang', 'cover.webp'), truncated);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a declared-size mismatch must fail closed');
  assert.match(
    result.stderr,
    /langlang cover is invalid or missing: WebP RIFF declared size exceeds the actual file length/,
  );
});

test('a non-regular file at a registered slot must fail the gate without hanging', (t) => {
  // readFile on a FIFO with no writer blocks forever; the lstat legs only
  // refused symlinks, so a named pipe at a registered slot wedged the
  // release build instead of failing it (probed round-5). mkfifo
  // EFFECTIVITY is probed once per host (see fifoCapable above): Git-for-Windows
  // runners ship mkfifo on PATH yet the FIFO it reports creating is not
  // Node-visible (the round-6 CI red — the gate then rightly reported the
  // ENOENT the test was not about).
  if (skipForFifoCapability(t)) return;
  const staged = stageAppRoot(t);
  const fifoPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');
  fs.rmSync(fifoPath);
  assert.equal(spawnSync('mkfifo', [fifoPath]).status, 0);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a FIFO at a registered slot must fail closed');
  assert.match(result.stderr, /registered slot is not a regular file: lingling\/cover\.webp/);
});

test('a manifest that is not an array must produce the formatted report in release mode', (t) => {
  // A scalar manifest fails validateManifest, but the raw value used to flow
  // into the release placeholder loop and crash with a bare TypeError —
  // discarding every accumulated error message before the report printed
  // (probed round-5). The gate must fail closed with the real errors named.
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  fs.writeFileSync(manifestPath, '5\n');
  const result = runValidator(staged, { args: ['--release'] });
  assert.equal(result.status, 1, 'a scalar manifest must fail closed');
  assert.match(result.stderr, /manifest must be an array/);
  assert.doesNotMatch(result.stderr, /TypeError/);
});

test('a `[null]` manifest element must reach the formatted report in release mode', (t) => {
  // The non-array guard fixed the whole-value crash, but a JSON array can
  // also carry null elements: member access on one used to crash the release
  // placeholder loop with the same bare TypeError, discarding the
  // accumulated report. A non-object element is not a releasable pet, so it
  // fails the same check and the formatted errors still print.
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  fs.writeFileSync(manifestPath, '[null]\n');
  const result = runValidator(staged, { args: ['--release'] });
  assert.equal(result.status, 1, 'a `[null]` manifest must fail closed');
  assert.match(result.stderr, /unknown is still marked as a placeholder/);
  assert.doesNotMatch(result.stderr, /TypeError/);
});

test('a manifest element whose id is missing or non-string must reach the formatted report', (t) => {
  // Round 10: an object element that failed the id check still pushed its
  // raw `pet.id` into the id list, so the per-id legs crashed on
  // `path.join(assetRoot, undefined, …)` with a bare TypeError that
  // discarded the accumulated report — the same crash class the non-array
  // and `[null]` guards close. Only a checked non-empty string may join the
  // id list now.
  for (const [label, broken] of [['missing', () => ({ name: 'x' })], ['non-string', () => ({ id: 7, name: 'x' })]]) {
    const staged = stageAppRoot(t);
    const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
    manifest[0] = broken();
    fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
    const result = runValidator(staged);
    assert.equal(result.status, 1, `an element with a ${label} id must fail closed`);
    assert.match(result.stderr, /manifest\[0\]\.id must be a non-empty string/);
    assert.doesNotMatch(result.stderr, /TypeError/, `a ${label} id must not crash the report`);
    assert.match(result.stderr, /pet asset validation failed/i, 'the accumulated report must still print');
  }
});

test('a manifest id that is a path must be refused and never probed outside the tree', (t) => {
  // Round 10: an id is a single directory name under the asset root; a
  // crafted id like `../..` made the per-id legs lstat, read and hash
  // whatever the traversal named (fail-closed exit, but probing outside the
  // tree violates the same containment family as the symlink discipline).
  // Plant sentinel files at the traversed location whose contents WOULD
  // produce distinctive per-id errors if probed, then assert no probe ran.
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  manifest[0].id = '../outside-pet';
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  const outsideDir = path.join(staged.root, 'src', 'assets', 'outside-pet');
  fs.mkdirSync(outsideDir);
  fs.writeFileSync(path.join(outsideDir, 'pet.json'), '{"id":"sentinel-do-not-probe"}\n');
  fs.writeFileSync(path.join(outsideDir, 'cover.webp'), vp8xWebp(77, 66));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a traversal id must fail closed');
  assert.match(result.stderr, /manifest\[0\]\.id must be a plain directory name/);
  assert.doesNotMatch(result.stderr, /TypeError/);
  assert.doesNotMatch(result.stderr, /outside-pet (pet\.json|cover|atlas)/,
    'per-id legs must never lstat or read through a traversal id');
});

test('a lossless VP8L payload is decoded and cross-checked like the lossy leg', (t) => {
  // Round 10: the VP8L decode branch had no fixture reaching it — the only
  // VP8L-shaped fixture sat beyond a declared RIFF end, so swapping the
  // width/height fields or dropping the 0x2f signature check passed the
  // whole suite. A real lossless cover at spec must pass (the decode branch
  // returns the right dims), and a lossless payload that disagrees with the
  // VP8X canvas must hit the same mismatch refusal as the lossy leg.
  const staged = stageAppRoot(t);
  const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');

  fs.writeFileSync(coverPath, vp8lWebp(192, 208));
  const plain = runValidator(staged);
  assert.equal(plain.status, 0, `a plain lossless cover at spec must pass: ${plain.stderr}`);
  assert.match(plain.stdout, /pet asset validation passed/);

  fs.writeFileSync(coverPath, vp8lWebp(192, 208, { canvas: { width: 192, height: 208 } }));
  const matching = runValidator(staged);
  assert.equal(matching.status, 0, `a matching lossless canvas must pass: ${matching.stderr}`);

  fs.writeFileSync(coverPath, vp8lWebp(100, 100, { canvas: { width: 192, height: 208 } }));
  const mismatched = runValidator(staged);
  assert.equal(mismatched.status, 1, 'a lossless canvas/payload mismatch must fail closed');
  assert.match(
    mismatched.stderr,
    /WebP VP8X canvas 192x208 does not match the image payload 100x100/,
  );

  // A dropped 0x2f signature check must turn this suite red too: corrupt
  // only the signature byte (12-byte RIFF header + 8-byte chunk header = 20),
  // leaving the 14-bit 192x208 dims intact.
  const badSignature = vp8lWebp(192, 208);
  badSignature[20] = 0x00;
  fs.writeFileSync(coverPath, badSignature);
  const noSignature = runValidator(staged);
  assert.equal(noSignature.status, 1, 'a VP8L payload without the 0x2f signature must fail closed');
  assert.match(
    noSignature.stderr,
    /lingling cover is invalid or missing: WebP dimensions were not found/,
  );
});

test('an under-declared RIFF size must refuse instead of walking outside the container', (t) => {
  // Round 10 corpus gap: only the over-declared shape was pinned; an
  // under-declared declared-size must hit the chunk-boundary refusal (a
  // chunk's data runs past the declared payload) rather than silently
  // truncating the walk.
  const staged = stageAppRoot(t);
  const complete = vp8xWebp(192, 208);
  const under = Buffer.from(complete);
  under.writeUInt32LE(complete.readUInt32LE(4) - 4, 4);
  fs.writeFileSync(path.join(staged.assetRoot, 'lingling', 'cover.webp'), under);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'an under-declared RIFF size must fail closed');
  assert.match(
    result.stderr,
    /lingling cover is invalid or missing: WebP chunk data exceeds the declared RIFF payload/,
  );
});

test('a VP8X-only declared region with a trailing fake VP8L must refuse the stub', (t) => {
  // The chunk walk used to run to buffer.length, so bytes past the declared
  // RIFF payload were parsed: a VP8X-only stub followed by a trailing fake
  // VP8L chunk (with plausible dimensions) returned the fake chunk's
  // dimensions instead of refusing the no-payload stub — a header-valid
  // junk file could pass the cover leg outright. The walk now stays inside
  // the declared container, so the trailing chunk is invisible and the stub
  // refusal fires.
  const staged = stageAppRoot(t);
  const fake = Buffer.alloc(13);
  fake.write('VP8L', 0, 'ascii');
  fake.writeUInt32LE(5, 4);
  fake[8] = 0x2f; // lossless signature
  const bits = (207 - 1) << 14 | (191 - 1); // 192x208 in the VP8L 14-bit fields
  fake.writeUInt32LE(bits, 9);
  const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');
  fs.rmSync(coverPath);
  fs.writeFileSync(coverPath, Buffer.concat([vp8xOnlyWebp(192, 208), fake]));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a trailing-fake-chunk stub must fail closed');
  assert.match(
    result.stderr,
    /lingling cover is invalid or missing: WebP declares extended dimensions but carries no VP8\/VP8L image payload/,
  );
});

test('an extended canvas that disagrees with the image payload must fail the gate', (t) => {
  // webpDimensions used to parse the VP8X canvas and then DISCARD it once a
  // real VP8/VP8L chunk followed, so a crafted asset (canvas 100x100 +
  // payload 192x208) passed the cover check that requires 192x208 — while
  // renderers honor the VP8X canvas and show 100x100. The mismatch is now
  // refused naming both dims; a matching canvas still passes (control), and
  // plain VP8/VP8L files without a VP8X are unaffected (the vp8Webp leg).
  const staged = stageAppRoot(t);
  const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');

  fs.writeFileSync(coverPath, vp8xWebp(100, 100, { payload: { width: 192, height: 208 } }));
  const mismatched = runValidator(staged);
  assert.equal(mismatched.status, 1, 'a canvas/payload mismatch must fail closed');
  assert.match(
    mismatched.stderr,
    /lingling cover is invalid or missing: WebP VP8X canvas 100x100 does not match the image payload 192x208/,
  );

  fs.writeFileSync(coverPath, vp8xWebp(192, 208));
  const control = runValidator(staged);
  assert.equal(control.status, 0, `a matching canvas must still pass: ${control.stderr}`);
  assert.match(control.stdout, /pet asset validation passed/);
});

test('a stray FIFO named *.webp must fail the scan instead of riding through silently', (t) => {
  // The scan collected only regular files, so a FIFO/socket/device named
  // `*.webp` was silently invisible while the registered-slot legs refuse
  // the same entry type — an inconsistent posture the review flagged. The
  // scan never reads entries (no wedge), but a non-regular entry is not a
  // servable asset either, so it is flagged like a symlink. mkfifo
  // EFFECTIVITY is probed once per host like the registered-slot leg above.
  if (skipForFifoCapability(t)) return;
  const staged = stageAppRoot(t);
  const fifoPath = path.join(staged.assetRoot, 'stray.webp');
  assert.equal(spawnSync('mkfifo', [fifoPath]).status, 0);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a stray FIFO webp must fail closed');
  assert.match(
    result.stderr,
    /non-regular entry is not allowed in the pet asset tree: stray\.webp/,
  );
});

test('a directory named *.webp must fail the scan instead of riding through', (t) => {
  // The scan recursed into directories, so a DIRECTORY named `stray.webp`
  // rode through the exact-set comparison (no regular .webp files inside)
  // while a same-named FIFO was refused as non-regular — an inconsistent
  // posture. The scan now refuses a webp-named directory outright instead
  // of walking into it; a revert turns this red.
  const staged = stageAppRoot(t);
  fs.mkdirSync(path.join(staged.assetRoot, 'stray.webp'));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a webp-named directory must fail closed');
  assert.match(
    result.stderr,
    /webp-named directory is not allowed in the pet asset tree: stray\.webp/,
  );
});

test('an upper-case webp-named directory must fail the scan like its lower-case form', (t) => {
  // Round 10: the directory name check is case-insensitive (matching the
  // file-branch discipline), but no fixture reached an UPPER-case name — a
  // case-sensitivity mutant passed the whole suite. STRAY.WEBP must refuse
  // exactly like stray.webp.
  const staged = stageAppRoot(t);
  fs.mkdirSync(path.join(staged.assetRoot, 'STRAY.WEBP'));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'an upper-case webp-named directory must fail closed');
  assert.match(
    result.stderr,
    /webp-named directory is not allowed in the pet asset tree: STRAY\.WEBP/,
  );
});

test('a symlinked manifest must fail the gate and never read the link target', (t) => {
  // The refusal message formats the LINK's own path: outside assetRoot it is
  // the absolute forward-slash link path, not a ../../ crawl. Reading must
  // never follow the link: point it at package.json (valid JSON, wrong
  // shape) and at a directory (EISDIR on read) and assert neither content
  // nor read errors from the target appear. Also point it at an in-tree file
  // (pet-registry.js) to pin inside-root target refusal.
  if (skipForSymlinkPrivilege(t)) return;
  const manifestTargets = [
    { target: path.join(appRoot, 'package.json'), type: 'file' },
    { target: appRoot, type: 'dir' },
    {
      targetInStaged: (staged) => path.join(staged.root, 'src', 'features', 'pet', 'pet-registry.js'),
      type: 'file',
    },
  ];
  for (const { target: outsideTarget, targetInStaged, type } of manifestTargets) {
    const staged = stageAppRoot(t);
    const target = targetInStaged ? targetInStaged(staged) : outsideTarget;
    const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
    fs.rmSync(manifestPath);
    linkFixture(target, manifestPath, type);
    for (const args of [[], ['--release']]) {
      const result = runValidator(staged, { args });
      assert.equal(result.status, 1, `a symlinked manifest must fail closed (args: ${args})`);
      assert.match(result.stderr, refusalRegex(staged.root, 'src/features/pet/pet-manifest.json'));
      assert.doesNotMatch(result.stderr, /cannot read manifest:/,
        'a symlinked manifest must never be readFile\'d');
      assert.doesNotMatch(result.stderr, /pet asset tree: \.\.\//u,
        'an outside-asset-tree link must not render as a ../../ crawl');
    }
  }
});

test('a symlinked registry must fail the gate and never read the link target', (t) => {
  // Outside-tree links print the link's absolute forward-slash path (not a
  // ../../ crawl); in-tree targets must be refused too. package.json and an
  // in-tree manifest do not contain the registry import line, so any
  // `registry must import the manifest SSOT` error proves the link target
  // was read despite being a symlink. Linking a directory would EISDIR on read.
  if (skipForSymlinkPrivilege(t)) return;
  for (const targetOf of [
    () => path.join(appRoot, 'package.json'),
    (staged) => path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json'),
  ]) {
    const staged = stageAppRoot(t);
    const registryPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-registry.js');
    fs.rmSync(registryPath);
    linkFixture(targetOf(staged), registryPath, 'file');
    for (const args of [[], ['--release']]) {
      const result = runValidator(staged, { args });
      assert.equal(result.status, 1, `a symlinked registry must fail closed (args: ${args})`);
      assert.match(result.stderr, refusalRegex(staged.root, 'src/features/pet/pet-registry.js'));
      assert.doesNotMatch(result.stderr, /registry must import the manifest SSOT/,
        'a symlinked registry must never be readFile\'d');
      assert.doesNotMatch(result.stderr, /cannot load registry:/);
    }
  }
});

test('a registry without a PET_LOADERS export must produce the formatted report', (t) => {
  // Object.keys(registry.PET_LOADERS) used to crash with a bare TypeError
  // when the registry module did not export the loader map, discarding the
  // accumulated report. The import line must stay so the SSOT check still
  // passes and the crash class (not the import check) is what is pinned.
  const staged = stageAppRoot(t);
  const registryPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-registry.js');
  fs.writeFileSync(
    registryPath,
    "import manifest from './pet-manifest.json';\nexport const DEFAULT_PET_ID = manifest[0]?.id ?? 'lingling';\n",
  );
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a loader-less registry must fail closed');
  assert.match(result.stderr, /registry must export a PET_LOADERS loader map/);
  assert.doesNotMatch(result.stderr, /TypeError/);
});

test('unrecognized arguments must refuse instead of silently downgrading the gate', (t) => {
  // The release legs (placeholder, SHA distinctness) only run under an
  // exact `--release`; a typo'd relay (`--Release`, `-r`) used to be ignored
  // and run normal mode with exit 0. Unknown flags now refuse at entry.
  const staged = stageAppRoot(t);
  const result = runValidator(staged, { args: ['--Release'] });
  assert.equal(result.status, 2, 'an unknown flag must refuse with a distinct exit code');
  assert.match(result.stderr, /unrecognized arguments: --Release/);
});

test('a pet.json that disagrees with the manifest must fail the gate', (t) => {
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  const packagePath = path.join(assetRoot, 'ace-taffy', 'pet.json');
  const packageManifest = JSON.parse(fs.readFileSync(packagePath, 'utf8'));
  packageManifest.displayName = 'Tampered Name';
  fs.writeFileSync(packagePath, `${JSON.stringify(packageManifest, null, 2)}\n`);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a tampered pet.json must fail closed');
  assert.match(result.stderr, /ace-taffy pet\.json displayName must match the manifest/);
});

test('an unregistered stray atlas must fail the gate scan', (t) => {
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.writeFileSync(path.join(assetRoot, 'lingling', 'stray-atlas.webp'), vp8xWebp(1536, 1872));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a stray atlas file must fail closed');
  assert.match(result.stderr, /unregistered atlas files found or registered atlases missing/);
  assert.match(result.stderr, /lingling\/stray-atlas\.webp/);
});

test('a deleted registered atlas must fail the gate scan', (t) => {
  // Only the stray leg of the exact-set comparison was exercised above.
  // Deleting a registered atlas exercises the missing leg: the gate must
  // still fail closed here (in the current validator the per-id read loop
  // refuses with ENOENT even if the scan's own set comparison were relaxed
  // to a subset check, so this fixture pins the fail-closed outcome rather
  // than isolating the scan leg).
  const staged = stageAppRoot(t);
  const { assetRoot } = staged;
  fs.rmSync(path.join(assetRoot, 'langlang', 'spritesheet.webp'));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a missing registered atlas must fail closed');
  assert.match(result.stderr, /unregistered atlas files found or registered atlases missing/);
  assert.match(result.stderr, /langlang\/spritesheet\.webp/);
});

test('a faithful app-root copy still passes the release gate (harness control)', (t) => {
  const staged = stageAppRoot(t);
  const result = runValidator(staged, { args: ['--release'] });
  assert.equal(result.status, 0, `faithful copy must pass --release: ${result.stderr}`);
  assert.match(result.stdout, /pet asset validation passed \(release mode\)/);
});

test('a corrupted tree fails the release gate and no environment variable redirects it', (t) => {
  // The release build runs this script with --release from
  // src-tauri/tauri.conf.json beforeBuildCommand. Corrupt the staged cover,
  // then point every plausible redirect at the pristine real tree: the gate
  // must still fail, in both modes.
  const staged = stageAppRoot(t);
  fs.writeFileSync(path.join(staged.assetRoot, 'lingling', 'cover.webp'), Buffer.from('this-is-not-a-webp'));
  for (const args of [[], ['--release']]) {
    for (const env of [
      { PINVOU_PET_ASSET_ROOT: realAssetRoot },
      { PINVOU_PET_ASSET_ROOT: '' },
    ]) {
      const result = runValidator(staged, { args, env });
      assert.equal(result.status, 1,
        `a corrupted tree must fail with args=${JSON.stringify(args)} env=${JSON.stringify(env)}: ${result.stdout}${result.stderr}`);
      assert.match(result.stderr, /lingling cover is invalid or missing: invalid WebP RIFF header/);
    }
  }
});

test('a missing cover must fail the gate', (t) => {
  const staged = stageAppRoot(t);
  fs.rmSync(path.join(staged.assetRoot, 'lingling', 'cover.webp'));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a missing cover must fail closed');
  assert.match(result.stderr, /lingling cover is invalid or missing: ENOENT/);
});

test('an atlas with an unparsable WebP header must fail the gate', (t) => {
  const staged = stageAppRoot(t);
  fs.writeFileSync(path.join(staged.assetRoot, 'langlang', 'spritesheet.webp'), Buffer.from('not-a-webp-at-all'));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a non-WebP atlas must fail closed');
  assert.match(result.stderr, /langlang atlas is invalid or missing: invalid WebP RIFF header/);
});

test('a lossy VP8 cover at the spec passes and off the spec fails', (t) => {
  // The lossy `VP8 ` branch is unreachable with the real assets (every cover
  // is VP8X), so it is pinned only by these synthetic fixtures: reading the
  // dimensions from the wrong offset, or dropping the 0x9d 0x01 0x2a
  // start-code check, must turn this suite red.
  const staged = stageAppRoot(t);
  const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');

  fs.writeFileSync(coverPath, vp8Webp(192, 208));
  const passing = runValidator(staged);
  assert.equal(passing.status, 0, `a spec-compliant lossy cover must pass: ${passing.stderr}`);

  fs.writeFileSync(coverPath, vp8Webp(192, 207));
  const short = runValidator(staged);
  assert.equal(short.status, 1, 'a short lossy cover must fail closed');
  assert.match(short.stderr, /lingling cover must be 192x208, got 192x207/);

  fs.writeFileSync(coverPath, vp8Webp(192, 208, { startCode: false }));
  const noStartCode = runValidator(staged);
  assert.equal(noStartCode.status, 1, 'a VP8 chunk without the start code must fail closed');
  assert.match(noStartCode.stderr, /lingling cover is invalid or missing: WebP dimensions were not found/);
});

test('a tampered manifest must fail the gate', (t) => {
  // Staging the whole app root makes the manifest layer reachable, so the
  // previously deferred "second seam" follow-up is unnecessary.
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  delete manifest[0].themeColor;
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a manifest with a missing key must fail closed');
  assert.match(result.stderr, /manifest\[0\] must have exactly/);
  assert.match(result.stderr, /manifest\[0\]\.themeColor must be a six-digit hex color/);
});

// Outside-asset-tree symlink refusals print the LINK's absolute forward-slash
// path (see symlinkRefusal in the validator); this builds the expected
// message regex for a staged-root link path, escaping the metacharacters a
// temp path may carry. Anchored at realpath(root) because on macOS the mkdtemp
// root itself may sit behind /var -> /private/var.
function refusalRegex(root, normalizedRelative) {
  const absolute = `${fs.realpathSync(root).replaceAll('\\', '/')}/${normalizedRelative}`;
  return new RegExp(`symlinked entry is not allowed in the pet asset tree: ${escapeRegExp(absolute)}`);
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

test('a symlinked stray atlas must fail the gate scan', (t) => {
  // readdir(withFileTypes) reports a symlink as neither file nor directory,
  // so the scan used to skip symlinked files and directories entirely.
  if (skipForSymlinkPrivilege(t)) return;
  const staged = stageAppRoot(t);
  linkFixture(
    path.join(staged.assetRoot, 'lingling', 'spritesheet.webp'),
    path.join(staged.assetRoot, 'lingling', 'stray-link.webp'),
    'file',
  );
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked stray atlas must fail closed');
  assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: lingling\/stray-link\.webp/);
});

test('a symlinked directory must fail the gate scan', (t) => {
  if (skipForSymlinkPrivilege(t)) return;
  const staged = stageAppRoot(t);
  linkFixture(path.join(staged.assetRoot, 'lingling'), path.join(staged.assetRoot, 'linked-pet'), 'dir');
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked pet directory must fail closed');
  assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: linked-pet/);
});

test('a case-variant stray atlas must fail the gate scan', (t) => {
  // The extension comparison used to be case-sensitive, so `stray.WEBP` rode
  // through the exact-set scan.
  const staged = stageAppRoot(t);
  fs.writeFileSync(path.join(staged.assetRoot, 'lingling', 'stray.WEBP'), vp8xWebp(1536, 1872));
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'an upper-case stray atlas must fail closed');
  assert.match(result.stderr, /unregistered atlas files found or registered atlases missing/);
  assert.match(result.stderr, /lingling\/stray\.WEBP/);
});

test('a pet still marked as a placeholder must fail the release gate', (t) => {
  // The release leg refuses placeholder pets (a placeholder must never ship);
  // dev mode deliberately tolerates them, so pin the --release invocation.
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  manifest[0].placeholder = true;
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  const result = runValidator(staged, { args: ['--release'] });
  assert.equal(result.status, 1, 'a placeholder pet must fail the release gate');
  assert.match(result.stderr, /lingling is still marked as a placeholder/);
});

test('a manifest description carrying $-sequences must still pass the gate', (t) => {
  // Behavioral leg of the function-replacer pin: with the old string
  // replacer, `$&`/`$'`/`` $` ``/`$$` from the description were expanded
  // into the injected registry source (`$&`/`$$` silently inside the JSON
  // string, `$'` loudly, `` $` `` silently only while the import line is
  // the file's first). The staged copy runs the real injection end to end,
  // so a revert to a string replacer turns this red on outcome.
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  manifest[0].description = 'covers $& $` $\' $$ and ${id} shapes verbatim';
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  // The pet.json cross-check reads the same description, so both sides of
  // that check must carry it (the gate is still the real cross-checked one).
  const packagePath = path.join(staged.assetRoot, 'lingling', 'pet.json');
  const packageManifest = JSON.parse(fs.readFileSync(packagePath, 'utf8'));
  packageManifest.description = manifest[0].description;
  fs.writeFileSync(packagePath, `${JSON.stringify(packageManifest, null, 2)}\n`);
  const result = runValidator(staged);
  assert.equal(result.status, 0, 'a $-bearing description is a valid manifest: ' + result.stderr);
  assert.match(result.stdout, /pet asset validation passed/);
});

test('a symlinked registered cover slot must fail the gate', (t) => {
  // Link to a wrong-dimension cover (100x100, inside and outside assetRoot):
  // if the validator followed the link (`lstat` -> `stat` mutant), it would
  // read a valid WebP with wrong dimensions and emit the dimension-mismatch
  // error. Asserting that error's absence proves readFile never followed
  // the link; a same-dimension target could not distinguish that mutant.
  if (skipForSymlinkPrivilege(t)) return;
  for (const insideAssetTree of [false, true]) {
    const staged = stageAppRoot(t);
    const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');
    const targetDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-cover-link-target-'));
    t.after(() => fs.rmSync(targetDir, { recursive: true, force: true }));
    const decoyCover = path.join(targetDir, 'cover.webp');
    fs.writeFileSync(decoyCover, vp8xWebp(100, 100));
    let target = decoyCover;
    if (insideAssetTree) {
      target = path.join(staged.assetRoot, 'decoy-cover.webp');
      fs.copyFileSync(decoyCover, target);
    }
    fs.rmSync(coverPath);
    linkFixture(target, coverPath, 'file');
    for (const args of [[], ['--release']]) {
      const result = runValidator(staged, { args });
      assert.equal(result.status, 1, `a symlinked registered cover must fail closed (args: ${args})`);
      assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: lingling\/cover\.webp/);
      assert.doesNotMatch(result.stderr, /cover must be 192x208/,
        'the cover link target must never be read and dimension-checked');
      assert.doesNotMatch(result.stderr, /lingling cover is invalid or missing/,
        'the cover link target must never produce read/parse errors either');
    }
  }
});

test('a symlinked pet.json must fail the gate', (t) => {
  // Same outcome pin as the cover slot above, plus the one distinguishing
  // assertion the two refusal layers allow: when the per-id lstat is
  // removed, the scan's identical symlink line still appears but the
  // pet.json cross-check errors ("must match the manifest") appear with it
  // — readFile followed the link and validated the target's content. Their
  // absence is what proves the read never happened.
  if (skipForSymlinkPrivilege(t)) return;
  const staged = stageAppRoot(t);
  const packagePath = path.join(staged.assetRoot, 'langlang', 'pet.json');
  fs.rmSync(packagePath);
  linkFixture(path.join(staged.assetRoot, 'lingling', 'pet.json'), packagePath, 'file');
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked pet.json must fail closed');
  assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: langlang\/pet\.json/);
  assert.doesNotMatch(result.stderr, /must match the manifest/);
});

test('a symlinked asset root must fail the gate', (t) => {
  // The scan's symlink refusal is one level deep; a symlinked ROOT would
  // swap the whole validated tree from under the gate while the scanner
  // walks its (legitimate) interior.
  if (skipForSymlinkPrivilege(t)) return;
  const staged = stageAppRoot(t);
  const real = staged.assetRoot;
  fs.rmSync(real, { recursive: true });
  linkFixture(realAssetRoot, real, 'dir');
  for (const args of [[], ['--release']]) {
    const result = runValidator(staged, { args });
    assert.equal(result.status, 1, 'a symlinked asset root must fail closed');
    assert.match(result.stderr, /the pet asset root itself must not be a symlink/);
  }
});

test('real cover VP8X canvas mismatches above 16383px and at any size fail both modes', (t) => {
  // P1: the old <=16383 canvas cross-check carve-out let a real cover with
  // its VP8X width byte changed to 16384 or 50000 pass --release, while
  // webpinfo and dwebp reject it (libwebp requires a non-animated still
  // WebP's canvas to equal its bitstream dims). Mutate only VP8X canvas
  // fields on the real cover bytes, keeping the real 192x208 VP8L payload.
  const staged = stageAppRoot(t);
  const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');
  const pristine = fs.readFileSync(coverPath);
  const vp8xData = findChunkData(pristine, 'VP8X');
  assert.ok(vp8xData > 0, 'real cover fixture must carry a VP8X chunk');

  for (const [width, height] of [
    [16384, 208],
    [50000, 208],
    [192, 16384],
    [192, 50000],
    [192, 209],
    [16383, 208],
  ]) {
    const mutated = Buffer.from(pristine);
    mutated.writeUIntLE(width - 1, vp8xData + 4, 3);
    mutated.writeUIntLE(height - 1, vp8xData + 7, 3);
    fs.writeFileSync(coverPath, mutated);
    for (const args of [[], ['--release']]) {
      const result = runValidator(staged, { args });
      assert.equal(
        result.status,
        1,
        `canvas ${width}x${height} mismatch must fail (args: ${args})`,
      );
      assert.match(
        result.stderr,
        new RegExp(
          `lingling cover is invalid or missing: WebP VP8X canvas ${width}x${height} does not match the image payload 192x208`,
        ),
      );
    }
  }

  // Pristine control on the same staged root.
  fs.writeFileSync(coverPath, pristine);
  const control = runValidator(staged, { args: ['--release'] });
  assert.equal(control.status, 0, `pristine real cover must pass --release: ${control.stderr}`);
});

function findChunkData(buffer, fourcc) {
  let offset = 12;
  while (offset + 8 <= buffer.length) {
    const type = buffer.toString('ascii', offset, offset + 4);
    const size = buffer.readUInt32LE(offset + 4);
    if (type === fourcc) return offset + 8;
    offset += 8 + size + (size % 2);
  }
  return -1;
}

test('symlinked ancestor directories below appRoot are refused before any read or traversal', (t) => {
  // P2: leaf-only lstat missed symlinked `src`, `src/features`,
  // `src/features/pet`, `src/assets` and `assetRoot/<id>` — including links
  // whose targets sit INSIDE the app root. Each fixture runs both default
  // and --release modes, and decoy targets carry distinctive content
  // markers proving nothing was read through the link.
  if (skipForSymlinkPrivilege(t)) return;

  const scenarios = [
    {
      label: 'src -> external copy',
      setup(staged, externalRoot) {
        const external = path.join(externalRoot, 'src-external');
        fs.cpSync(path.join(staged.root, 'src'), external, { recursive: true });
        fs.rmSync(path.join(staged.root, 'src'), { recursive: true });
        linkFixture(external, path.join(staged.root, 'src'), 'dir');
      },
      expectedLinkRelative: 'src',
    },
    {
      label: 'src -> inside-root directory',
      setup(staged) {
        const inside = path.join(staged.root, 'src-inside-copy');
        fs.cpSync(path.join(staged.root, 'src'), inside, { recursive: true });
        fs.rmSync(path.join(staged.root, 'src'), { recursive: true });
        linkFixture(inside, path.join(staged.root, 'src'), 'dir');
      },
      expectedLinkRelative: 'src',
    },
    {
      label: 'src/features -> external copy with broken manifest decoy',
      setup(staged, externalRoot) {
        const external = path.join(externalRoot, 'features-external');
        fs.cpSync(path.join(staged.root, 'src', 'features'), external, { recursive: true });
        fs.writeFileSync(path.join(external, 'pet', 'pet-manifest.json'), '{ broken external json');
        fs.rmSync(path.join(staged.root, 'src', 'features'), { recursive: true });
        linkFixture(external, path.join(staged.root, 'src', 'features'), 'dir');
      },
      expectedLinkRelative: 'src/features',
      forbiddenRead: /cannot read manifest:|cannot load registry:|broken external json/,
    },
    {
      label: 'src/features/pet -> external copy with broken manifest decoy',
      setup(staged, externalRoot) {
        const external = path.join(externalRoot, 'pet-feature-external');
        fs.cpSync(path.join(staged.root, 'src', 'features', 'pet'), external, { recursive: true });
        fs.writeFileSync(path.join(external, 'pet-manifest.json'), '{ broken pet-feature json');
        fs.rmSync(path.join(staged.root, 'src', 'features', 'pet'), { recursive: true });
        linkFixture(external, path.join(staged.root, 'src', 'features', 'pet'), 'dir');
      },
      expectedLinkRelative: 'src/features/pet',
      forbiddenRead: /cannot read manifest:|cannot load registry:/,
    },
    {
      label: 'src/assets -> external assets copy',
      setup(staged, externalRoot) {
        const external = path.join(externalRoot, 'assets-external');
        fs.cpSync(path.join(staged.root, 'src', 'assets'), external, { recursive: true });
        fs.rmSync(path.join(staged.root, 'src', 'assets'), { recursive: true });
        linkFixture(external, path.join(staged.root, 'src', 'assets'), 'dir');
      },
      expectedLinkRelative: 'src/assets',
    },
    {
      label: 'assetRoot/<id> -> external pet dir with wrong-dim cover decoy',
      setup(staged, externalRoot) {
        const external = path.join(externalRoot, 'lingling-external');
        fs.cpSync(path.join(staged.assetRoot, 'lingling'), external, { recursive: true });
        fs.writeFileSync(path.join(external, 'cover.webp'), vp8xWebp(111, 222));
        fs.rmSync(path.join(staged.assetRoot, 'lingling'), { recursive: true });
        linkFixture(external, path.join(staged.assetRoot, 'lingling'), 'dir');
      },
      expectedAssetRelative: 'lingling',
      forbiddenRead: /111x222|lingling cover must be|lingling pet\.json/,
    },
    {
      label: 'assetRoot/<id> -> inside-assetRoot pet dir with wrong-dim cover decoy',
      setup(staged) {
        const inside = path.join(staged.assetRoot, 'lingling-decoy-target');
        fs.cpSync(path.join(staged.assetRoot, 'lingling'), inside, { recursive: true });
        fs.writeFileSync(path.join(inside, 'cover.webp'), vp8xWebp(111, 222));
        fs.rmSync(path.join(staged.assetRoot, 'lingling'), { recursive: true });
        linkFixture(inside, path.join(staged.assetRoot, 'lingling'), 'dir');
      },
      expectedAssetRelative: 'lingling',
      forbiddenRead: /111x222|lingling cover must be|lingling pet\.json/,
    },
  ];

  for (const scenario of scenarios) {
    for (const args of [[], ['--release']]) {
      const staged = stageAppRoot(t);
      const externalRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-ancestor-ext-'));
      t.after(() => fs.rmSync(externalRoot, { recursive: true, force: true }));
      scenario.setup(staged, externalRoot);
      const result = runValidator(staged, { args });
      assert.equal(result.status, 1, `${scenario.label} must fail closed (args: ${args})`);
      const expectedRefusal = scenario.expectedAssetRelative
        ? new RegExp(`symlinked entry is not allowed in the pet asset tree: ${scenario.expectedAssetRelative}$`, 'm')
        : refusalRegex(staged.root, scenario.expectedLinkRelative);
      assert.match(
        result.stderr,
        expectedRefusal,
        `${scenario.label}: expected refusal of the symlinked component itself, got:\n${result.stderr}`,
      );
      if (scenario.forbiddenRead) {
        assert.doesNotMatch(result.stderr, scenario.forbiddenRead, scenario.label);
      }
    }
  }
});

test('symlinked src/assets/pet directory refuses with the asset-root symlink message', (t) => {
  if (skipForSymlinkPrivilege(t)) return;
  for (const args of [[], ['--release']]) {
    const staged = stageAppRoot(t);
    const external = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-assetroot-ext-'));
    t.after(() => fs.rmSync(external, { recursive: true, force: true }));
    fs.cpSync(staged.assetRoot, external, { recursive: true });
    fs.rmSync(staged.assetRoot, { recursive: true });
    linkFixture(external, staged.assetRoot, 'dir');
    const result = runValidator(staged, { args });
    assert.equal(result.status, 1, `symlinked assetRoot must fail (args: ${args})`);
    assert.match(result.stderr, /the pet asset root itself must not be a symlink/);
  }
});

test('the suite did not silently skip whole fixture families (exact skip guard)', () => {
  // Non-tautological: expected skip count is computed from the two probed
  // host capabilities, NOT bounded by the maximum number of skippable tests.
  // On a symlink-capable FIFO-capable host (macOS) the expected count is 0,
  // so any skip at all fails this guard. When a capability is absent, the
  // expected count is the exact number of gated test bodies (counted from
  // this file's `if (skipFor...) return;` guards), and skippedTests is a Set
  // of test names so a test skipping twice cannot mask an extra skip.
  const selfSource = fs.readFileSync(fileURLToPath(import.meta.url), 'utf8');
  const countGuards = (prefix) => selfSource.split(prefix + ' return;').length - 1;
  const symlinkSkipTests = countGuards('if (skipForSymlinkPrivilege(t))');
  const fifoSkipTests = countGuards('if (skipForFifoCapability(t))');
  assert.ok(symlinkSkipTests > 0 && fifoSkipTests === 2, 'guard census must find the gated test bodies');
  const expected = (symlinkCapable ? 0 : symlinkSkipTests) + (fifoCapable ? 0 : fifoSkipTests);
  assert.equal(
    skippedTests.size,
    expected,
    `${skippedTests.size} distinct tests skipped (expected ${expected} for capabilities `
    + `symlink=${symlinkCapable}, fifo=${fifoCapable}): ${[...skippedTests].join(' | ')}`,
  );
});
