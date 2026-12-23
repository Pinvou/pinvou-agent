#!/usr/bin/env node
import { createHash } from 'node:crypto';
import { lstat, readFile, readdir, realpath } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const manifestPath = path.join(appRoot, 'src', 'features', 'pet', 'pet-manifest.json');
const registryPath = path.join(appRoot, 'src', 'features', 'pet', 'pet-registry.js');
// The asset root is derived from this script's own location and is NOT
// overridable by the environment. This script is the release asset gate
// (src-tauri/tauri.conf.json beforeBuildCommand runs it with --release) and
// part of `npm test`, so an ambient variable that redirects it would let a
// build validate a different tree than the one it ships. The gate test stages
// a complete app root (scripts/ + src/features/pet/ + src/assets/pet/) in a
// temp directory and runs the staged copy of this script instead.
const assetRoot = path.join(appRoot, 'src', 'assets', 'pet');
const expectedIds = ['lingling', 'langlang', 'ace-taffy'];
const atlasRowsByVersion = Object.freeze({ 1: 9, 2: 11 });
// Exact-match relay from tauri.conf.json beforeBuildCommand (`--release`).
// Unknown arguments refuse instead of being ignored: a typo in the relay
// (`--Release`, `-r`) must not silently downgrade the release gate — the
// placeholder and SHA-distinctness legs would be skipped without a sound.
const argvFlags = process.argv.slice(2);
const unknownFlags = argvFlags.filter((flag) => flag !== '--release');
if (unknownFlags.length > 0) {
  console.error(`pet asset validation refused: unrecognized arguments: ${unknownFlags.join(', ')}`);
  process.exit(2);
}
const releaseMode = argvFlags.includes('--release');
const errors = [];

function check(condition, message) {
  if (!condition) errors.push(message);
}

function sorted(values) {
  return [...values].sort(); // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is exactly what the assertions expect
}

function sameValues(actual, expected) {
  return JSON.stringify(sorted(actual)) === JSON.stringify(sorted(expected));
}

function validateManifest(manifest) {
  check(Array.isArray(manifest), 'manifest must be an array');
  if (!Array.isArray(manifest)) return [];

  check(manifest.length === 3, 'manifest must contain exactly three pets');
  const ids = [];
  const requiredKeys = [
    'description',
    'id',
    'name',
    'placeholder',
    'spriteVersionNumber',
    'themeColor',
  ];

  manifest.forEach((pet, index) => {
    const label = `manifest[${index}]`;
    check(pet !== null && typeof pet === 'object' && !Array.isArray(pet), `${label} must be an object`);
    if (pet === null || typeof pet !== 'object' || Array.isArray(pet)) return;

    check(sameValues(Object.keys(pet), requiredKeys), `${label} must have exactly ${requiredKeys.join(', ')}`);
    check(typeof pet.id === 'string' && pet.id.length > 0, `${label}.id must be a non-empty string`);
    // An id is used as a single path segment under the asset root, so path
    // separators and dot segments would make the per-id legs probe (and
    // SHA-256) files OUTSIDE the tree — same containment family as the
    // symlink discipline. Accumulated here, and the per-id legs skip such an
    // id below, so nothing outside the tree is ever read.
    check(
      typeof pet.id === 'string' && !/[/\\]/.test(pet.id) && pet.id !== '.' && pet.id !== '..',
      `${label}.id must be a plain directory name`,
    );
    check(typeof pet.name === 'string' && pet.name.length > 0, `${label}.name must be a non-empty string`);
    check(
      typeof pet.description === 'string' && pet.description.length > 0,
      `${label}.description must be a non-empty string`,
    );
    check(
      typeof pet.themeColor === 'string' && /^#[0-9A-Fa-f]{6}$/.test(pet.themeColor),
      `${label}.themeColor must be a six-digit hex color`,
    );
    check(typeof pet.placeholder === 'boolean', `${label}.placeholder must be an explicit boolean`);
    check(
      Number.isInteger(pet.spriteVersionNumber)
        && Object.hasOwn(atlasRowsByVersion, pet.spriteVersionNumber),
      `${label}.spriteVersionNumber must be 1 or 2`,
    );
    // Only a non-empty string id can join the per-id legs: the checks above
    // accumulate the formatted error for anything else, and pushing the raw
    // value used to crash `path.join(assetRoot, id, …)` with a bare TypeError
    // that discarded the whole accumulated report (the same crash class the
    // non-array and `[null]` manifest guards close).
    if (typeof pet.id === 'string' && pet.id.length > 0) {
      ids.push(pet.id);
    }
  });

  check(new Set(ids).size === ids.length, 'manifest pet IDs must be unique');
  check(sameValues(ids, expectedIds), `manifest IDs must be exactly ${expectedIds.join(', ')}`);
  check(
    JSON.stringify(ids) === JSON.stringify(expectedIds),
    `manifest pet order must be ${expectedIds.join(' -> ')}`,
  );
  return ids;
}

async function loadRegistry(registrySource, manifest) {
  const importLine = "import manifest from './pet-manifest.json';";
  check(registrySource.includes(importLine), 'registry must import the manifest SSOT');
  if (!registrySource.includes(importLine)) return null;

  // A function replacer, not a string: a manifest description containing a
  // `$`-sequence would otherwise be expanded as a replacement pattern.
  // `$'` corrupts the injected module structure and fails the import (loud);
  // `` $` `` is silent only while the import line is the file's first line
  // (the pre-match text it splices in is empty — any content added above it
  // turns the corruption loud); `$&` and `$$` slip inside the JSON string
  // and silently corrupt the inlined manifest copy, so a string replacer
  // could make the gate pass on a manifest that never reaches the app
  // verbatim. The behavioral leg below pins the loud direction.
  const executableSource = registrySource.replace(
    importLine,
    () => `const manifest = ${JSON.stringify(manifest)};`,
  );
  const dataUrl = `data:text/javascript;base64,${Buffer.from(executableSource).toString('base64')}`;
  return import(dataUrl);
}

// One message shape for every symlink refusal: the LINK's own path is
// separator-normalized so Windows reports the same forward-slash form the
// CI leg pins (the raw relative path carries native separators there). A
// link sitting outside the asset tree would render as a misleading `../../`
// crawl, so those print the link's absolute path (forward-slash normalized)
// instead. The link's target is never resolved for this message.
function symlinkRefusal(filePath) {
  const relative = path.relative(assetRoot, filePath).replaceAll('\\', '/');
  if (relative === '..' || relative.startsWith('../')) {
    return `symlinked entry is not allowed in the pet asset tree: ${filePath.replaceAll('\\', '/')}`;
  }
  return `symlinked entry is not allowed in the pet asset tree: ${relative}`;
}

const reportedSymlinks = new Set();

function reportSymlink(symlinkPath) {
  if (reportedSymlinks.has(symlinkPath)) return;
  reportedSymlinks.add(symlinkPath);
  errors.push(symlinkPath === assetRoot
    ? 'the pet asset root itself must not be a symlink'
    : symlinkRefusal(symlinkPath));
}

// lstat EVERY ancestor directory component from appRoot down to targetPath's
// parent (or targetPath itself for a directory target with includeLeaf) and
// refuse the first symlinked component BEFORE any deeper lstat, readdir or
// readFile can traverse it. Leaf-only lstat missed symlinked `src`, `src/assets`,
// `src/features`, pet directories and manifest/registry parents. Callers then
// lstat the leaf right before readFile/readdir so a leaf symlink is refused
// too (and never readFile'd). lstat'ing fixed segments avoids realpath casing
// mismatches on case-insensitive filesystems; realpath containment is checked
// on the resolved directory chain immediately before the caller's read.
async function checkPathChain(targetPath, { includeLeaf = false } = {}) {
  const relative = path.relative(appRoot, targetPath);
  if (relative === '' || relative === '..' || relative.startsWith(`..${path.sep}`)
    || path.isAbsolute(relative)) {
    throw new Error(`refused path outside the app root: ${targetPath}`);
  }
  const segments = relative.split(path.sep);
  if (!includeLeaf) segments.pop();
  let current = appRoot;
  for (const segment of segments) {
    current = path.join(current, segment);
    const stat = await lstat(current);
    if (stat.isSymbolicLink()) {
      return { symlinkPath: current };
    }
  }
  const [realRoot, realCurrent] = await Promise.all([realpath(appRoot), realpath(current)]);
  const realRelative = path.relative(realRoot, realCurrent);
  if (realRelative === '..' || realRelative.startsWith(`..${path.sep}`) || path.isAbsolute(realRelative)) {
    throw new Error(`resolved path escapes the app root: ${targetPath}`);
  }
  return { symlinkPath: null };
}

async function listWebpFiles(directory) {
  const entries = await readdir(directory, { withFileTypes: true });
  const files = [];
  for (const entry of entries) {
    const entryPath = path.join(directory, entry.name);
    if (entry.isSymbolicLink()) {
      // Fail closed. For a symlink both isFile() and isDirectory() are false,
      // so a symlinked file or directory would be invisible to this scan and
      // could carry an unregistered atlas (or point outside the asset tree).
      reportSymlink(entryPath);
      continue;
    }
    if (entry.isDirectory()) {
      // A DIRECTORY named `*.webp` (case-insensitive) used to ride through:
      // the scan recursed into it, found no regular .webp files inside, and
      // the exact-set comparison never saw it — while a same-named FIFO was
      // refused as non-regular below. Refuse it outright instead of walking
      // in: a webp-named directory is not a servable asset either.
      if (entry.name.toLowerCase().endsWith('.webp')) {
        errors.push(`webp-named directory is not allowed in the pet asset tree: ${path.relative(assetRoot, entryPath).replaceAll('\\', '/')}`);
        continue;
      }
      files.push(...await listWebpFiles(entryPath));
    } else if (entry.isFile()) {
      if (entry.name.toLowerCase().endsWith('.webp')) {
        // Case-insensitive: a stray `stray.WEBP` is still a WebP asset and must
        // not ride through the unregistered-atlas scan on a case-only rename.
        files.push(entryPath);
      }
    } else {
      // Neither symlink, directory nor regular file (FIFO, socket, device):
      // the registered-slot legs refuse such entries outright, and a FIFO
      // named `*.webp` must not be silently invisible to this scan — flag it
      // like a symlink instead of skipping it without a sound (the scan never
      // reads entries, so there is no wedge, but a non-regular entry is not a
      // servable asset either).
      errors.push(`non-regular entry is not allowed in the pet asset tree: ${path.relative(assetRoot, entryPath).replaceAll('\\', '/')}`);
    }
  }
  return files;
}

// A renderer honors the VP8X canvas, and libwebp itself refuses an extended
// STILL WebP whose VP8X canvas disagrees with its VP8/VP8L image payload
// (webpinfo "Errors detected", dwebp BITSTREAM_ERROR — reproduced on the real
// 192x208 cover with canvas widths 16383, 16384 and 50000). The old <= 16383
// carve-out wrongly assumed canvas > 16383 legitimately differs from payload
// dims and returned the small payload dims anyway, letting undecodable files
// pass. A still VP8X file (direct VP8/VP8L payload, not ANIM/ANMF) must match
// unconditionally at ANY canvas size; plain VP8/VP8L without VP8X are unaffected.
function checkedImageDimensions(extendedCanvas, dimensions) {
  if (extendedCanvas
    && (extendedCanvas.width !== dimensions.width || extendedCanvas.height !== dimensions.height)) {
    throw new Error(
      `WebP VP8X canvas ${extendedCanvas.width}x${extendedCanvas.height} does not match the image payload ${dimensions.width}x${dimensions.height}`,
    );
  }
  return dimensions;
}

function webpDimensions(buffer) {
  if (buffer.length < 16 || buffer.toString('ascii', 0, 4) !== 'RIFF'
    || buffer.toString('ascii', 8, 12) !== 'WEBP') {
    throw new Error('invalid WebP RIFF header');
  }

  // The declared RIFF payload must fit the actual file: a header-valid stub
  // declaring more than it carries is a truncated/corrupt download, not a
  // servable image.
  if (buffer.readUInt32LE(4) + 8 > buffer.length) {
    throw new Error('WebP RIFF declared size exceeds the actual file length');
  }

  // The chunk walk stays inside the DECLARED container: an under-declared
  // size must not let dimensions be sourced from trailing bytes outside it
  // (a VP8X-only declared region followed by a fake VP8L chunk used to
  // return the fake chunk's dimensions instead of refusing the stub).
  const riffEnd = 8 + buffer.readUInt32LE(4);
  let offset = 12;
  let extendedCanvas;
  while (offset + 8 <= riffEnd) {
    const type = buffer.toString('ascii', offset, offset + 4);
    const size = buffer.readUInt32LE(offset + 4);
    const data = offset + 8;
    if (data + size > riffEnd) {
      throw new Error('WebP chunk data exceeds the declared RIFF payload');
    }

    // An extended-format file records its canvas in VP8X, but the canvas
    // alone is not an image: a VP8X-only stub with junk instead of a VP8/VP8L
    // payload declared the right dimensions and passed this gate (probed).
    // The canvas is kept and only returned once a real image chunk follows.
    if (type === 'VP8X' && size >= 10) {
      extendedCanvas = {
        width: 1 + buffer.readUIntLE(data + 4, 3),
        height: 1 + buffer.readUIntLE(data + 7, 3),
      };
    }
    if (type === 'VP8L' && size >= 5 && buffer[data] === 0x2f) {
      const bits = buffer.readUInt32LE(data + 1);
      return checkedImageDimensions(extendedCanvas, {
        width: 1 + (bits & 0x3fff),
        height: 1 + ((bits >>> 14) & 0x3fff),
      });
    }
    if (type === 'VP8 ' && size >= 10
      && buffer[data + 3] === 0x9d && buffer[data + 4] === 0x01 && buffer[data + 5] === 0x2a) {
      return checkedImageDimensions(extendedCanvas, {
        width: buffer.readUInt16LE(data + 6) & 0x3fff,
        height: buffer.readUInt16LE(data + 8) & 0x3fff,
      });
    }

    offset = data + size + (size % 2);
  }
  if (extendedCanvas) {
    throw new Error('WebP declares extended dimensions but carries no VP8/VP8L image payload');
  }
  throw new Error('WebP dimensions were not found');
}

async function main() {
  // The scan below refuses symlinked ENTRIES one level down; also refuse a
  // symlink anywhere from `src`/`src/assets` down to the asset ROOT itself,
  // and do not walk a tree rooted at a symlinked component.
  let assetRootClean = false;
  try {
    const rootChain = await checkPathChain(assetRoot, { includeLeaf: true });
    if (rootChain.symlinkPath) {
      reportSymlink(rootChain.symlinkPath);
    } else {
      assetRootClean = true;
    }
  } catch {
    // Missing root: the per-id reads and scan below report the actionable ENOENT.
    assetRootClean = true;
  }

  let manifest;
  try {
    // Symlink discipline on the whole component chain, and never readFile
    // through a symlinked manifest (nor through a symlinked ancestor).
    const manifestChain = await checkPathChain(manifestPath);
    if (manifestChain.symlinkPath) {
      reportSymlink(manifestChain.symlinkPath);
      manifest = [];
    } else {
      const manifestStat = await lstat(manifestPath);
      if (manifestStat.isSymbolicLink()) {
        reportSymlink(manifestPath);
        manifest = [];
      } else {
        manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
      }
    }
  } catch (error) {
    // Same separator normalization as every per-pet message: the raw Node
    // message renders paths with native separators on Windows, and these
    // legs can embed the asset-root path.
    errors.push(`cannot read manifest: ${error.message.replaceAll('\\', '/')}`);
    manifest = [];
  }
  const manifestIds = validateManifest(manifest);

  let registry = null;
  try {
    const registryChain = await checkPathChain(registryPath);
    if (registryChain.symlinkPath) {
      reportSymlink(registryChain.symlinkPath);
    } else {
      const registryStat = await lstat(registryPath);
      if (registryStat.isSymbolicLink()) {
        reportSymlink(registryPath);
      } else {
        const registrySource = await readFile(registryPath, 'utf8');
        registry = await loadRegistry(registrySource, manifest);
      }
    }
  } catch (error) {
    errors.push(`cannot load registry: ${error.message.replaceAll('\\', '/')}`);
  }

  if (registry) {
    // A registry module without the PET_LOADERS export used to crash
    // Object.keys with a bare TypeError, discarding the accumulated report —
    // the same crash class the non-array manifest guard below fixes.
    const loaderMap = registry.PET_LOADERS;
    const loaderIds = loaderMap !== null && typeof loaderMap === 'object'
      ? Object.keys(loaderMap)
      : null;
    if (loaderIds) {
      check(sameValues(loaderIds, manifestIds), 'manifest IDs and registry loader keys must match exactly');
      for (const id of loaderIds) {
        check(typeof registry.PET_LOADERS[id]?.cover === 'function', `${id} must have a cover loader`);
        check(typeof registry.PET_LOADERS[id]?.atlas === 'function', `${id} must have an atlas loader`);
      }
    } else {
      check(false, 'registry must export a PET_LOADERS loader map');
    }
  }

  const atlasBuffers = [];
  for (const id of manifestIds) {
    // The containment check in validateManifest already accumulated the
    // formatted error; skip the legs so a crafted id (`../..`) never makes
    // them lstat, read, or hash anything outside the asset tree.
    if (/[/\\]/.test(id) || id === '.' || id === '..') continue;
    const pet = manifest.find((entry) => entry?.id === id);
    const coverPath = path.join(assetRoot, id, 'cover.webp');
    const atlasPath = path.join(assetRoot, id, 'spritesheet.webp');
    const packagePath = path.join(assetRoot, id, 'pet.json');

    try {
      // checkPathChain stops at the first symlinked ancestor (such as the pet
      // directory itself) before any lstat/readFile beneath it; the leaf lstat
      // then refuses a symlinked slot before readFile could follow it. The
      // isFile() check extends the fail-closed posture to non-regular files:
      // readFile on a FIFO with no writer blocks forever (probed).
      const packageChain = await checkPathChain(packagePath);
      if (packageChain.symlinkPath) {
        reportSymlink(packageChain.symlinkPath);
      } else {
        const packageStat = await lstat(packagePath);
        if (packageStat.isSymbolicLink()) {
          reportSymlink(packagePath);
        } else if (!packageStat.isFile()) {
          errors.push(`registered slot is not a regular file: ${path.relative(assetRoot, packagePath).replaceAll('\\', '/')}`);
        } else {
          const packageManifest = JSON.parse(await readFile(packagePath, 'utf8'));
          check(packageManifest.id === id, `${id} pet.json id must match the manifest`);
          check(packageManifest.displayName === pet?.name, `${id} pet.json displayName must match the manifest`);
          check(packageManifest.description === pet?.description, `${id} pet.json description must match the manifest`);
          check(
            packageManifest.spriteVersionNumber === pet?.spriteVersionNumber,
            `${id} pet.json spriteVersionNumber must match the manifest`,
          );
          check(
            packageManifest.spritesheetPath === 'spritesheet.webp',
            `${id} pet.json spritesheetPath must be spritesheet.webp`,
          );
        }
      }
    } catch (error) {
      // The message embeds Node's raw error, whose path is rendered with
      // native separators; normalize so Windows reports the same shape the
      // symlink messages above do (the CI leg pins the forward-slash form).
      errors.push(`${id} pet.json is invalid or missing: ${error.message.replaceAll('\\', '/')}`);
    }

    for (const [kind, filePath] of [['cover', coverPath], ['atlas', atlasPath]]) {
      try {
        // Refuse a symlink at any component (src/assets, pet dir, or the file
        // itself) before readFile could follow it to the link's target.
        // isFile() covers the same non-regular-file wedge as above.
        const fileChain = await checkPathChain(filePath);
        if (fileChain.symlinkPath) {
          reportSymlink(fileChain.symlinkPath);
          continue;
        }
        const fileStat = await lstat(filePath);
        if (fileStat.isSymbolicLink()) {
          reportSymlink(filePath);
          continue;
        }
        if (!fileStat.isFile()) {
          errors.push(`registered slot is not a regular file: ${path.relative(assetRoot, filePath).replaceAll('\\', '/')}`);
          continue;
        }
        const buffer = await readFile(filePath);
        if (kind === 'atlas') {
          atlasBuffers.push([id, buffer]);
          const dimensions = webpDimensions(buffer);
          const rows = atlasRowsByVersion[pet?.spriteVersionNumber];
          if (rows) {
            const expectedHeight = 208 * rows;
            check(
              dimensions.width === 1536 && dimensions.height === expectedHeight,
              `${id} v${pet.spriteVersionNumber} atlas must be 1536x${expectedHeight}, got ${dimensions.width}x${dimensions.height}`,
            );
          }
        } else {
          // The cover must be a valid WebP at the single-frame spec too:
          // otherwise a renamed junk file passes the release gate and only
          // surfaces as "cover failed to load" on the settings page.
          const dimensions = webpDimensions(buffer);
          check(
            dimensions.width === 192 && dimensions.height === 208,
            `${id} cover must be 192x208, got ${dimensions.width}x${dimensions.height}`,
          );
        }
      } catch (error) {
        // Same separator normalization as the pet.json catch above: the raw
        // Node message renders paths with native separators on Windows.
        errors.push(`${id} ${kind} is invalid or missing: ${error.message.replaceAll('\\', '/')}`);
      }
    }
  }

  // Never readdir through a symlinked assetRoot/ancestor into an external tree.
  if (assetRootClean) {
    try {
      const allWebpFiles = await listWebpFiles(assetRoot);
      const actualAtlases = allWebpFiles
        .filter((filePath) => path.basename(filePath) !== 'cover.webp')
        .map((filePath) => path.relative(assetRoot, filePath).replaceAll('\\', '/'));
      const expectedAtlases = manifestIds.map((id) => `${id}/spritesheet.webp`);
      check(
        sameValues(actualAtlases, expectedAtlases),
        `unregistered atlas files found or registered atlases missing: ${actualAtlases.join(', ')}`,
      );
    } catch (error) {
      // Separator normalization like every sibling catch (this leg can embed
      // the asset-root path, which carries native separators on Windows).
      errors.push(`cannot scan pet assets: ${error.message.replaceAll('\\', '/')}`);
    }
  }

  if (releaseMode) {
    // Guard the iteration: a manifest that is not an array already failed
    // validateManifest above, but the raw value flowing into this loop used
    // to crash with a bare TypeError (discarding every accumulated error
    // message) instead of reaching the formatted report below (probed). A
    // JSON array can also carry null (or scalar) elements: guard the member
    // access the same way — a non-object element is not a releasable pet, so
    // it fails the same check (probed with a `[null]` manifest).
    for (const pet of Array.isArray(manifest) ? manifest : []) {
      const isObject = pet !== null && typeof pet === 'object';
      check(isObject && pet.placeholder === false,
        `${isObject && pet.id ? pet.id : 'unknown'} is still marked as a placeholder`);
    }
    const hashes = atlasBuffers.map(([id, buffer]) => [
      id,
      createHash('sha256').update(buffer).digest('hex'),
    ]);
    check(
      new Set(hashes.map(([, hash]) => hash)).size === manifestIds.length,
      'release atlases must have pairwise-distinct SHA-256 hashes',
    );
  }

  if (errors.length > 0) {
    console.error(`pet asset validation failed (${releaseMode ? 'release' : 'normal'} mode):`);
    for (const error of errors) console.error(`- ${error}`);
    process.exitCode = 1;
    return;
  }

  console.log(`pet asset validation passed (${releaseMode ? 'release' : 'normal'} mode)`);
}

await main();
