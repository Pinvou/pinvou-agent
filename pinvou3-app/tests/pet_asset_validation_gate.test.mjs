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
// leg, the function-replacer shape of the registry injection (its
// `$`-sequence inertness is only observable at the source level while the
// shipped manifest carries no `$`), and the fact that a corrupted tree fails
// both normal and `--release` mode regardless of the environment.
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
// Skip tally for the hollow-suite guard at the bottom of the file: every
// conditional skip increments it, and the final test fails when the count
// grows past the legitimately skippable legs — a refactor that silently
// skipped whole fixture families (or a runner that skipped everything)
// would otherwise render green while testing nothing.
let skipCount = 0;
const realAssetRoot = path.join(appRoot, 'src', 'assets', 'pet');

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
  // release build instead of failing it (probed round-5). mkfifo is a
  // coreutils tool, but AVAILABILITY is not EFFECTIVITY: Git-for-Windows
  // runners ship mkfifo on PATH yet the FIFO it reports creating is not
  // Node-visible (the round-6 CI red — the gate then rightly reported the
  // ENOENT the test was not about). Probe effectivity instead: stage a
  // probe FIFO and require lstat to report one, else skip loudly (the
  // Windows CI leg covers the symlink legs instead).
  const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-fifo-probe-'));
  let fifoWorks = false;
  try {
    const probePath = path.join(probeDir, 'probe.fifo');
    if (spawnSync('mkfifo', [probePath]).status === 0) {
      try {
        fifoWorks = fs.lstatSync(probePath).isFIFO();
      } catch {
        fifoWorks = false;
      }
    }
  } finally {
    fs.rmSync(probeDir, { recursive: true, force: true });
  }
  if (!fifoWorks) {
    skipCount += 1;
    t.skip('mkfifo cannot create a Node-visible FIFO on this host');
    return;
  }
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
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  manifest[0].id = '../../..';
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a traversal id must fail closed');
  assert.match(result.stderr, /manifest\[0\]\.id must be a plain directory name/);
  assert.doesNotMatch(result.stderr, /TypeError/);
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
  // EFFECTIVITY is probed exactly like the registered-slot FIFO leg above.
  const probeDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pinvou-fifo-probe-'));
  let fifoWorks = false;
  try {
    const probePath = path.join(probeDir, 'probe.fifo');
    if (spawnSync('mkfifo', [probePath]).status === 0) {
      try {
        fifoWorks = fs.lstatSync(probePath).isFIFO();
      } catch {
        fifoWorks = false;
      }
    }
  } finally {
    fs.rmSync(probeDir, { recursive: true, force: true });
  }
  if (!fifoWorks) {
    skipCount += 1;
    t.skip('mkfifo cannot create a Node-visible FIFO on this host');
    return;
  }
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

test('a symlinked manifest must fail the gate', (t) => {
  // The asset-tree reads all lstat before reading; the manifest and the
  // registry are part of the same shipped tree and used to be read through
  // symlinks without a sound. The refusal message reuses the shared helper;
  // the link lives outside the asset root, so it renders as the absolute
  // forward-slash path instead of the misleading `../../` crawl (targets
  // inside the tree keep the tree-relative form).
  const staged = stageAppRoot(t);
  const manifestPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-manifest.json');
  fs.rmSync(manifestPath);
  if (!linkOrSkip(t, path.join(appRoot, 'package.json'), manifestPath, 'file')) return;
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked manifest must fail closed');
  assert.match(
    result.stderr,
    refusalRegex(staged.root, 'src/features/pet/pet-manifest.json'),
  );
  assert.doesNotMatch(result.stderr, /pet asset tree: \.\.\//u,
    'an outside-tree target must not render as a ../../ crawl');
});

test('a symlinked registry must fail the gate', (t) => {
  // Same outside-tree rendering as the manifest leg: the absolute
  // forward-slash path, not a `../../` crawl from the asset root.
  const staged = stageAppRoot(t);
  const registryPath = path.join(staged.root, 'src', 'features', 'pet', 'pet-registry.js');
  fs.rmSync(registryPath);
  if (!linkOrSkip(t, path.join(appRoot, 'package.json'), registryPath, 'file')) return;
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked registry must fail closed');
  assert.match(
    result.stderr,
    refusalRegex(staged.root, 'src/features/pet/pet-registry.js'),
  );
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

// Outside-tree symlink refusals print the absolute forward-slash target
// path (see symlinkRefusal in the validator); this builds the expected
// message regex for a staged-root path, escaping the metacharacters a temp
// path may carry.
function refusalRegex(root, normalizedRelative) {
  // The gate reports outside-tree symlink targets by their resolved absolute
  // path; on macOS the mkdtemp root itself may sit behind /var -> /private/var,
  // so the expectation must be anchored at the realpath, not the raw prefix.
  const absolute = `${fs.realpathSync(root).replaceAll('\\', '/')}/${normalizedRelative}`;
  return new RegExp(`symlinked entry is not allowed in the pet asset tree: ${escapeRegExp(absolute)}`);
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

// Creating the fixture symlinks needs filesystem privilege on Windows; a
// runner without it skips the leg loudly instead of failing the suite (the
// Windows CI leg runs these where the privilege exists). Returns false
// after the skip so the caller can abort the test body — throwing here
// used to render the skip as a diagnostic failure line.
function linkOrSkip(t, target, linkPath, type) {
  try {
    fs.symlinkSync(target, linkPath, type);
  } catch (error) {
    if (error.code === 'EPERM' || error.code === 'EACCES') {
      skipCount += 1;
      t.skip(`runner without symlink privilege (${error.code}); the leg needs it to stage the fixture`);
      return false;
    }
    throw error;
  }
  return true;
}

test('a symlinked stray atlas must fail the gate scan', (t) => {
  // readdir(withFileTypes) reports a symlink as neither file nor directory,
  // so the scan used to skip symlinked files and directories entirely.
  const staged = stageAppRoot(t);
  if (!linkOrSkip(t,
    path.join(staged.assetRoot, 'lingling', 'spritesheet.webp'),
    path.join(staged.assetRoot, 'lingling', 'stray-link.webp'),
    'file',
  )) return;
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked stray atlas must fail closed');
  assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: lingling\/stray-link\.webp/);
});

test('a symlinked directory must fail the gate scan', (t) => {
  const staged = stageAppRoot(t);
  if (!linkOrSkip(t, path.join(staged.assetRoot, 'lingling'), path.join(staged.assetRoot, 'linked-pet'), 'dir')) return;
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

test('the registry injection must replace through a function', () => {
  // A string replacer would expand `$`-sequences from the user-editable
  // manifest description into the injected registry source. `$'` corrupts
  // the module structure and fails the import (loud); `$&` and `$$` slip
  // inside the JSON string and silently corrupt the inlined manifest copy —
  // the worse direction, a gate pass on a manifest that never reaches the
  // app verbatim. The behavioral pin below covers the outcome; this shape
  // pin keeps a revert visible even if a refactor renames the identifiers
  // the behavioral test exercises through the staged copy.
  const source = fs.readFileSync(path.join(appRoot, 'scripts', 'validate-pet-assets.mjs'), 'utf8');
  assert.match(
    source,
    /registrySource\.replace\(\s*importLine,\s*\(\) =>/,
    'the manifest injection must not pass the replacement as a plain string',
  );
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
  // Outcome pin: the per-id lstat and the unregistered-atlas scan both
  // refuse the link, and (probed round-5) they emit the identical message,
  // so this fixture cannot isolate the per-id check by output alone. Its
  // real function is the fail-closed outcome — readFile must never follow
  // the link and cross-check the target's content — which the scan alone
  // only catches after the read already happened.
  const staged = stageAppRoot(t);
  const coverPath = path.join(staged.assetRoot, 'lingling', 'cover.webp');
  fs.rmSync(coverPath);
  if (!linkOrSkip(t, path.join(staged.assetRoot, 'langlang', 'cover.webp'), coverPath, 'file')) return;
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked registered cover must fail closed');
  assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: lingling\/cover\.webp/);
});

test('a symlinked pet.json must fail the gate', (t) => {
  // Same outcome pin as the cover slot above, plus the one distinguishing
  // assertion the two refusal layers allow: when the per-id lstat is
  // removed, the scan's identical symlink line still appears but the
  // pet.json cross-check errors ("must match the manifest") appear with it
  // — readFile followed the link and validated the target's content. Their
  // absence is what proves the read never happened.
  const staged = stageAppRoot(t);
  const packagePath = path.join(staged.assetRoot, 'langlang', 'pet.json');
  fs.rmSync(packagePath);
  if (!linkOrSkip(t, path.join(staged.assetRoot, 'lingling', 'pet.json'), packagePath, 'file')) return;
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked pet.json must fail closed');
  assert.match(result.stderr, /symlinked entry is not allowed in the pet asset tree: langlang\/pet\.json/);
  assert.doesNotMatch(result.stderr, /must match the manifest/);
});

test('a symlinked asset root must fail the gate', (t) => {
  // The scan's symlink refusal is one level deep; a symlinked ROOT would
  // swap the whole validated tree from under the gate while the scanner
  // walks its (legitimate) interior.
  const staged = stageAppRoot(t);
  const real = staged.assetRoot;
  fs.rmSync(real, { recursive: true });
  if (!linkOrSkip(t, realAssetRoot, real, 'dir')) return;
  const result = runValidator(staged);
  assert.equal(result.status, 1, 'a symlinked asset root must fail closed');
  assert.match(result.stderr, /the pet asset root itself must not be a symlink/);
});

test('the suite did not silently skip whole fixture families (skip guard)', () => {
  // Round-8 bound fix: the comment said seven symlink legs + two mkfifo
  // fixtures (nine skippable sites — there are seven `linkOrSkip` call
  // sites and two mkfifo probes) while the guard allowed five, so a
  // symlink-unprivileged runner false-red the suite on legitimate skips.
  // The bound now matches the real skippable-site census; anything beyond
  // nine means whole families stopped running, so the suite went green
  // while testing nothing — fail loudly instead.
  assert.ok(
    skipCount <= 9,
    `${skipCount} legs skipped: whole fixture families are not running on this host`,
  );
});
