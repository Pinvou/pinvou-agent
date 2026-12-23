const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const { windowsBundleTargets } = require("../scripts/tauri/build.js");
const { stageWindowsInstaller } = require("../scripts/tauri/windows-installer.js");

const appRoot = path.resolve(__dirname, "..");
const repoRoot = path.resolve(appRoot, "..");
const readRepo = (...parts) =>
  fs.readFileSync(path.join(repoRoot, ...parts), "utf8");
const readApp = (...parts) => fs.readFileSync(path.join(appRoot, ...parts), "utf8");

// Comment stripping is a precondition for every source-text pin below. The
// `^[^\r\n#]*throw …` idiom only rejects a `#` on the throw's own line, so a
// `<# … #>` block comment wrapped around a whole guard still leaves its throw
// on a line whose only prefix is whitespace, and a trailing `#` decoy after a
// gutted statement satisfies a bare assert.match. Anchors are still resolved
// against the raw text; only the matched code is comment-free, and line counts
// are preserved so `^`/`$` anchors stay line-accurate.
const blankCommentBody = (match) => match.replace(/[^\r\n]/gu, " ");
// A `#` inside a quoted string is data, not a comment: walk the line tracking
// quote state (PowerShell doubles ''/"" and escapes with a backtick) and cut at
// the first unquoted `#`.
const stripPowerShellLineComment = (line) => {
  let quote = null;
  for (let index = 0; index < line.length; index += 1) {
    const character = line[index];
    if (quote === "'") {
      if (character === "'") quote = null;
    } else if (quote === '"') {
      if (character === "`") index += 1;
      else if (character === '"') quote = null;
    } else if (character === "'" || character === '"') {
      quote = character;
    } else if (character === "#") {
      // Pad the removed tail so offsets stay identical to the raw text: the
      // guards below match slices of the pre-stripped file at raw offsets,
      // which is what lets a block comment opened OUTSIDE a slice still blank
      // the guard inside it.
      return line.slice(0, index).padEnd(line.length, " ");
    }
  }
  return line;
};
const stripPowerShellComments = (source) =>
  source
    .replace(/<#[\s\S]*?#>/gu, match => blankCommentBody(match))
    .split("\n")
    .map(stripPowerShellLineComment)
    .join("\n");
// Same for C#: `//` line comments and `/* … */` blocks, with string and char
// literals (backslash escapes, `""` doubling) kept intact so a URL inside a
// string is never mistaken for a comment.
const stripCSharpLineComment = (line) => {
  let quote = null;
  for (let index = 0; index < line.length; index += 1) {
    const character = line[index];
    if (quote === '"' || quote === "'") {
      if (character === "\\") index += 1;
      else if (character === quote) quote = null;
    } else if (character === '"' || character === "'") {
      quote = character;
    } else if (character === "/" && line[index + 1] === "/") {
      return line.slice(0, index).padEnd(line.length, " ");
    }
  }
  return line;
};
const stripCSharpComments = (source) =>
  source
    .replace(/\/\*[\s\S]*?\*\//gu, match => blankCommentBody(match))
    .split("\n")
    .map(stripCSharpLineComment)
    .join("\n");

const gitmodules = readRepo(".gitmodules");
const lock = JSON.parse(
  readApp(
    "src-tauri",
    "config",
    "platforms",
    "windows",
    "runtime",
    "x86_64.lock.json",
  ),
);
const windowsConfig = JSON.parse(
  readApp("src-tauri", "config", "platforms", "windows", "tauri.conf.json"),
);
const initScript = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "init-submodule.ps1",
);
const runtimeScript = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "resolve-runtime.ps1",
);
// Pre-stripped copies: offsets are identical to the raw text (blanking pads,
// never removes), so the guards below match slices of the stripped file at
// their raw anchors — a block comment opened anywhere before the slice still
// blanks the guard inside it and the resolve guards fire loud red.
const runtimeScriptStripped = stripPowerShellComments(runtimeScript);
const initScriptStripped = stripPowerShellComments(initScript);
const pythonDependencyRuntimeTest = readApp(
  "tests",
  "windows_python_dependency_contract.ps1",
);
const packageJson = JSON.parse(readApp("package.json"));
const runtimeManifestContract = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "runtime-manifest-contract.ps1",
);
const onnxRuntimeScript = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "stage-onnx-runtime.ps1",
);
const onnxRuntimeSmoke = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "test-onnx-runtime.ps1",
);
const runtimeManifestHarness = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "test-runtime-manifest-contract.ps1",
);
const releaseAssetsScript = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "release-assets.ps1",
);
const releaseAssetsStripped = stripPowerShellComments(releaseAssetsScript);
// Stripped so a block comment cannot disable the expectedBytes guard while
// the text pins keep matching it; anchors elsewhere stay raw.
const runtimeReleaseBody = stripCSharpComments(readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "RuntimeReleaseBody.cs",
));
const runtimeReleaseTunnel = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "RuntimeReleaseTunnel.cs",
);
const runtimeReleaseTunnelStripped = stripCSharpComments(runtimeReleaseTunnel);
// PR-added pin groups run independently so one failed assertion is reported
// alongside the other groups' failures instead of hiding them.
const addedPinFailures = [];
function runAddedPins(label, body) {
  try {
    body();
  } catch (error) {
    addedPinFailures.push(`${label}: ${error.message}`);
  }
}
// Pins that slice or count source text must not be satisfiable by prose: a
// comment carrying the pinned call text used to keep them green while the
// real statement was gone (mutation-proven decoy-green). Strip whole-line
// comments and block comments before slicing/counting. Kept deliberately
// simple and deterministic: the packaging sources carry no comment-shaped
// text inside string literals (no <#/#> spans and no line-leading // in the
// PowerShell scripts, no # lines or verbatim strings in the C# payloads), so
// a token-aware parser is unnecessary. `/* ... */` stripping is C#-only —
// the PowerShell sources contain glob patterns like "payload/**" that a
// naive block-span match would corrupt.
function stripPsComments(text) {
  return text
    .replace(/<#[\s\S]*?#>/gu, "")
    .split(/\r?\n/u)
    .filter((line) => !line.trimStart().startsWith("#"))
    .join("\n");
}
function stripCsComments(text) {
  return text
    .replace(/\/\*[\s\S]*?\*\//gu, "")
    .split(/\r?\n/u)
    .filter((line) => !line.trimStart().startsWith("//"))
    .join("\n");
}
const installerHook = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "nsis",
  "installer-hooks.nsh",
);
const vcRedistTempPreflightPath = path.join(
  appRoot,
  "src-tauri",
  "packaging",
  "windows",
  "nsis",
  "vcredist-temp-preflight.ps1",
);
const vcRedistTempPreflight = fs.readFileSync(vcRedistTempPreflightPath, "utf8");
const runtimeWrapper = readApp("scripts", "tauri", "windows-runtime.js");
const installerAdapter = readApp("scripts", "tauri", "windows-installer.js");
const buildScript = readApp("scripts", "tauri", "build.js");
const bridgeScript = readApp("scripts", "tauri", "codex-bridge.js");
const releaseWorkflow = readRepo(".github", "workflows", "release-packages.yml");
const prWorkflow = readRepo(".github", "workflows", "pr-check.yml");

assert.match(
  gitmodules,
  /\[submodule "private-runtimes\/windows"\][\s\S]*?url = https:\/\/github\.com\/Pinvou\/pinvou3-windows-runtime\.git[\s\S]*?update = none/,
  "private Windows runtime must be pinned as a non-automatic submodule",
);
assert.equal(lock.schemaVersion, 2);
assert.equal(lock.target, "windows-x86_64");
assert.equal(lock.source.type, "git-submodule");
assert.equal(lock.source.path, "private-runtimes/windows");
assert.equal(lock.source.url, "https://github.com/Pinvou/pinvou3-windows-runtime.git");
assert.match(lock.source.commit, /^[0-9a-f]{40}$/u);
assert.match(lock.manifest.sha256, /^[0-9a-f]{64}$/u);
assert.match(lock.vcRedist.minimumVersion, /^\d+\.\d+\.\d+\.\d+$/u);

const [vcMajor, vcMinor, vcBuild, vcRevision] = lock.vcRedist.minimumVersion
  .split(".")
  .map(Number);
assert.ok(
  [vcMajor, vcMinor, vcBuild, vcRevision].every(Number.isSafeInteger),
  "VC++ minimum version components must be safe integers",
);

const gitlink = spawnSync(
  "git",
  ["ls-files", "--stage", "--", lock.source.path],
  { cwd: repoRoot, encoding: "utf8" },
);
assert.equal(gitlink.error, undefined);
assert.equal(gitlink.status, 0, gitlink.stderr);
assert.match(
  gitlink.stdout,
  new RegExp(`^160000 ${lock.source.commit} 0\\t${lock.source.path.replace("/", "\\/")}`),
  "superproject gitlink must match the runtime lock",
);

for (const contract of [
  "Get-SuperprojectGitlinkCommit",
  "Windows runtime submodule commit mismatch",
  "manifest SHA-256",
  "Test-LfsPointer",
  "Test-ManagedArchiveExpansion",
  "Test-StagedFilesAgainstTrustedManifest",
  "System.IO.Compression.ZipFile",
  "Write-Utf8WithoutBom",
  "Write-Utf8Atomically",
  "Test-StageManifest",
  ".stage-manifest.json",
  "Get-CachedVerifiedManifest",
  "Enter-ResolverLock",
  ".resolver.lock",
  "Get-RuntimeDescriptorContent",
  "onnxRuntimeDylib",
  'delivery = "download-on-first-use"',
  "Test-PythonDependencyTarget",
  "Test-PythonDependencyTargets",
  "Test-PythonWheelTarget",
  "python_dependencies",
  "windows-x64",
  "files.pythonhosted.org",
]) {
  assert.ok(runtimeScript.includes(contract), `runtime staging must retain ${contract}`);
}
const reusableStageStart = runtimeScript.indexOf("function Test-VerifiedStageReusable");
const freshStageStart = runtimeScript.indexOf("function Stage-Submodule", reusableStageStart);
const onnxDescriptorStart = runtimeScript.indexOf(
  "function Get-OnnxDevDescriptorContent",
  freshStageStart,
);
assert.ok(reusableStageStart >= 0 && freshStageStart > reusableStageStart);
assert.ok(onnxDescriptorStart > freshStageStart);
assert.match(
  runtimeScript.slice(reusableStageStart, freshStageStart),
  /Test-PythonDependencyTargets/,
  "verified stage reuse must revalidate bundled Python ABI and wheel locks",
);
runAddedPins("stage reuse gates", () => {
  const reuseSlice = stripPsComments(runtimeScript.slice(reusableStageStart, freshStageStart));
  const reuseTreeCheck = reuseSlice.indexOf(
    "Test-StagedFilesAgainstTrustedManifest -Root $stagingRoot -TrustedEntries $Manifest.stagedFiles",
  );
  const reuseManifestCheck = reuseSlice.indexOf(
    "Test-StageManifest -ManifestPath $stageManifestPath -TrustedEntries $Manifest.stagedFiles",
  );
  assert.ok(
    reuseTreeCheck >= 0 && reuseManifestCheck > reuseTreeCheck,
    "stage reuse must re-run the stagedFiles trust-anchor pass before consulting the stage manifest, inside Test-VerifiedStageReusable itself",
  );
});
runAddedPins("stage manifest reuse has no 2 MB size refusal", () => {
  const testStageManifestStart = runtimeScript.indexOf("function Test-StageManifest");
  const testStageManifestEnd = runtimeScript.indexOf("function Find-ComponentArchive", testStageManifestStart);
  assert.ok(testStageManifestStart >= 0 && testStageManifestEnd > testStageManifestStart);
  const testStageManifestBody = stripPsComments(runtimeScript.slice(testStageManifestStart, testStageManifestEnd));
  assert.doesNotMatch(
    testStageManifestBody,
    /2\s*MB/iu,
    "Test-StageManifest must not refuse reuse by a 2 MB manifest size cap: PS 5.1 ConvertFrom-Json allows Int32.MaxValue and reuse already compares identity + per-entry sha256",
  );
  assert.match(testStageManifestBody, /ConvertFrom-Json/u);
  const contentFnStart = runtimeScript.indexOf("function Get-StageManifestContent");
  const contentFnEnd = runtimeScript.indexOf("function Write-StageManifest", contentFnStart);
  assert.ok(contentFnStart >= 0 && contentFnEnd > contentFnStart);
  assert.doesNotMatch(
    stripPsComments(runtimeScript.slice(contentFnStart, contentFnEnd)),
    /2\s*MB/iu,
    "Get-StageManifestContent must not claim a false ~2 MB Windows PowerShell 5.1 serializer cap",
  );
});
assert.match(
  runtimeScript.slice(freshStageStart, onnxDescriptorStart),
  /Assert-FreshStagePythonDependencies/,
  "fresh runtime staging must validate bundled Python ABI and wheel locks",
);
assert.match(
  pythonDependencyRuntimeTest,
  /ABI mismatch must fail closed/,
  "PowerShell contract must exercise fail-closed ABI validation",
);
assert.match(
  runtimeScript,
  /\$null = & \$pythonExe -I -S -B -c \$probe/u,
  "ABI probe stdout must be discarded so stray output cannot flip the exit-code check",
);
assert.match(
  packageJson.scripts["test:windows-runtime"],
  /windows_python_dependency_contract\.ps1/u,
  "the windows runtime npm chain must execute the python dependency contract, or the ps1 loses its only CI runner",
);
assert.match(runtimeScript, /Get-Sha256 -Path \$sourcePath/u);
const releaseManifestReaderStart = runtimeScript.indexOf("function Read-CompatibleRuntimeManifest");
const releaseManifestReaderEnd = runtimeScript.indexOf("function Test-LfsPointer");
assert.ok(
  releaseManifestReaderStart !== -1 && releaseManifestReaderEnd > releaseManifestReaderStart,
  "the Read-CompatibleRuntimeManifest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const releaseManifestReaderCode = runtimeScriptStripped.slice(
  releaseManifestReaderStart,
  releaseManifestReaderEnd,
);
runAddedPins("release manifest schema gates", () => {
  assert.match(runtimeScript, /\[int\]\$manifest\.schemaVersion -ne 2/u);
  assert.doesNotMatch(runtimeScript, /schemaVersion -notin/u);
  assert.match(releaseAssetsScript, /\[int\]\$manifest\.schemaVersion -ne 2/u);
  assert.doesNotMatch(releaseAssetsScript, /schemaVersion -notin/u);
  const reader = runtimeScript.slice(
    runtimeScript.indexOf("function Read-CompatibleRuntimeManifest"),
    runtimeScript.indexOf("function Test-LfsPointer"),
  );
  assert.match(reader, /-not \$manifest\.stagedFiles/u);
  assert.match(
    runtimeScript,
    /Test-StagedFilesAgainstTrustedManifest -Root \$temporaryRoot -TrustedEntries \$Manifest\.stagedFiles/u,
  );
  assert.match(
    releaseManifestReaderCode,
    /if \(\s*\[int\]\$manifest\.schemaVersion -ne 2 -or\s*\[string\]\$manifest\.target -ne \[string\]\$lock\.target -or\s*-not \$manifest\.stagedFiles -or\s*@\(\$manifest\.stagedFiles\)\.Count -eq 0\s*\)\s*\{\s*throw "Windows runtime submodule manifest schema or target is incompatible\."/u,
    "the resolver's release-manifest gate must reach its throw through the full four-clause condition (a tolerant or short-circuited form leaves the resolver reading a manifest schema it does not understand)",
  );
  assert.doesNotMatch(
    releaseManifestReaderCode,
    /schemaVersion\s*-\w+\s*1\b/u,
    "the resolver's release-manifest gate must not gain a secondary literal version",
  );
  assert.doesNotMatch(
    releaseManifestReaderCode,
    /-and \$false|\$false -and|-or \$true|\$true -or/u,
    "the resolver's release-manifest schema gate must not gain a short-circuit that voids its condition",
  );
  assert.doesNotMatch(
    releaseAssetsScript,
    /schemaVersion\s*-\w+\s*1\b/u,
    "the transport's schema gate must not gain a secondary literal version either",
  );
  assert.match(
    releaseAssetsStripped,
    /\[int\]\$manifest\.schemaVersion -ne 2/u,
    "the transport must gate schemaVersion 2 in executable code, not only inside a comment",
  );
  const transportSchemaGateStart = releaseAssetsStripped.indexOf(
    "if ([int]$manifest.schemaVersion -ne 2",
  );
  const transportSchemaGateThrow = releaseAssetsStripped.indexOf(
    "throw 'Unsupported runtime Release manifest.'",
    transportSchemaGateStart,
  );
  const transportSchemaGateEnd = releaseAssetsStripped.indexOf(
    "\n",
    transportSchemaGateThrow,
  );
  assert.ok(
    transportSchemaGateStart !== -1 &&
      transportSchemaGateThrow > transportSchemaGateStart &&
      transportSchemaGateEnd > transportSchemaGateThrow,
    "the transport schema-gate anchors must resolve (a vacuous slice would pass on unrelated copies)",
  );
  const transportSchemaGate = releaseAssetsStripped.slice(
    transportSchemaGateStart,
    transportSchemaGateEnd,
  );
  assert.match(
    transportSchemaGate,
    /if \(\[int\]\$manifest\.schemaVersion -ne 2\s*-or\s*\[string\]\$manifest\.target -cne 'windows-x86_64'\s*-or\s*@\(\$manifest\.files\)\.Count -eq 0\) \{\s*throw 'Unsupported runtime Release manifest\.'/u,
    "the transport's schema gate must reach its throw through the full condition (a tolerant or short-circuited form leaves the sync reading a manifest schema it does not understand)",
  );
  assert.doesNotMatch(
    transportSchemaGate,
    /-and \$false|\$false -and|-or \$true|\$true -or/u,
    "the transport's schema gate must not gain a short-circuit that voids its condition",
  );
});

runAddedPins("verification layer bodies", () => {
  const verifiedManifestStart = runtimeScriptStripped.indexOf("function Get-VerifiedManifest");
  const verifiedManifestEnd = runtimeScriptStripped.indexOf("function Get-VerifiedOnnxManifest");
  assert.ok(verifiedManifestStart !== -1 && verifiedManifestEnd > verifiedManifestStart);
  const verifiedManifestBody = runtimeScriptStripped.slice(verifiedManifestStart, verifiedManifestEnd);
  assert.match(
    verifiedManifestBody,
    /if \(\(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entry\.sha256\) \{\s*throw "Locked Windows runtime file SHA-256 mismatch: \$\(\$entry\.path\)"/u,
    "full verify must re-hash every staged file against the locked manifest and throw on mismatch, not merely detect it",
  );
  const cachedVerifiedStart = runtimeScriptStripped.indexOf("function Get-CachedVerifiedManifest");
  const cachedVerifiedEnd = runtimeScriptStripped.indexOf("function Get-StagedRelativePaths");
  assert.ok(cachedVerifiedStart !== -1 && cachedVerifiedEnd > cachedVerifiedStart);
  const cachedVerifiedBody = runtimeScriptStripped.slice(cachedVerifiedStart, cachedVerifiedEnd);
  assert.match(
    cachedVerifiedBody,
    /if \(\$VerifyContent -and \(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entry\.sha256\) \{\s*return \$null/u,
    "cached re-validation must re-hash content behind its -VerifyContent gate and reject the entry on mismatch",
  );
  const verifiedOnnxStart = runtimeScriptStripped.indexOf("function Get-VerifiedOnnxManifest");
  const verifiedOnnxEnd = runtimeScriptStripped.indexOf("function Get-CachedVerifiedManifest");
  assert.ok(verifiedOnnxStart !== -1 && verifiedOnnxEnd > verifiedOnnxStart);
  const verifiedOnnxCode = runtimeScriptStripped.slice(verifiedOnnxStart, verifiedOnnxEnd);
  assert.match(
    verifiedOnnxCode,
    /if \(\[long\]\$item\.Length -ne \[long\]\$entries\[0\]\.bytes -or \(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entries\[0\]\.sha256\) \{\s*throw "Locked ONNX Runtime archive failed verification: \$sourcePath"/u,
    "the ONNX verification layer must re-hash the archive against the locked manifest and fail closed through its throw",
  );
  assert.doesNotMatch(
    verifiedOnnxCode,
    /-and \$false|\$false -and|-or \$true|\$true -or/u,
    "the ONNX verification layer must not gain a short-circuit that voids its condition",
  );
  assert.match(
    runtimeScriptStripped,
    /-not \$manifest\.stagedFiles -or\r?\n\s*[@]\(\$manifest\.stagedFiles\)\.Count -eq 0/u,
    "the release-manifest reader must keep its up-front stagedFiles null/empty gate",
  );
});
assert.match(runtimeManifestContract, /Manifest\.stagedFiles/u);
assert.match(runtimeScript, /runtime-manifest-contract\.ps1/u);
assert.match(
  runtimeScript,
  /\[int\]\$lock\.schemaVersion -ne 2 -or \[string\]\$lock\.source\.type -ne "git-submodule"/u,
);
assert.match(runtimeManifestContract, /Get-CanonicalWindowsRuntimeManifestPath/u);
assert.match(runtimeManifestContract, /\$null -eq \$Manifest\.stagedFiles/u);
assert.match(runtimeManifestContract, /Dictionary\[string, object\]/u);
assert.match(runtimeManifestContract, /Windows runtime lifecycle contains an extra file/u);
assert.match(runtimeManifestContract, /Windows runtime staged file failed verification/u);
// Missing stagedFiles entry metadata must be named by the diagnostic (entry
// index + missing fields) instead of degrading into the generic per-file
// verification failure, and the verification failure itself must name the
// failed field with both sides (a size drift is not a content drift).
assert.match(
  runtimeManifestContract,
  /is missing metadata: \$\(\$missingMetadata -join ', '\)/u,
  "missing stagedFiles entry metadata must be named by the diagnostic (path/bytes/sha256)",
);
assert.match(runtimeManifestContract, /failed verification \(bytes: manifest/u);
assert.match(runtimeManifestContract, /failed verification \(sha256: manifest/u);
// Windows PowerShell 5.1 spawned under a pwsh 7 parent (CI step shells, pwsh
// terminals) inherits pwsh's PSModulePath: Get-FileHash then raises
// CommandNotFound and Get-Acl resolves the unloadable PowerShell 7 module,
// so the native harnesses die before their assertions while the aggregate
// CI step still reports green. Each direct 5.1 entry point must restore the
// host default module path before its first module-dependent cmdlet.
const modulePathGuard =
  /PSVersionTable\.PSVersion\.Major -lt 6[\s\S]*?System32\\WindowsPowerShell\\v1\.0\\Modules/u;
assert.match(
  runtimeManifestContract,
  modulePathGuard,
  "the shared runtime manifest library must restore the 5.1 module path for every dot-sourcing entry point",
);
assert.match(
  vcRedistTempPreflight,
  modulePathGuard,
  "the VC++ temp preflight must restore the 5.1 module path itself (no shared library runs before it)",
);
assert.match(
  initScript,
  modulePathGuard,
  "the runtime init script must restore the 5.1 module path before its lock-file hashing",
);
const resolverDotSource = runtimeScript.indexOf(
  '. (Join-Path $PSScriptRoot "runtime-manifest-contract.ps1")',
);
const resolverAddType = runtimeScript.indexOf("Add-Type -AssemblyName");
assert.ok(
  resolverDotSource >= 0 && resolverDotSource < resolverAddType,
  "the resolver must dot-source the shared library before Add-Type so the module path is restored first",
);
const syncAssetsFnStart = releaseAssetsStripped.indexOf("function Sync-RuntimeReleaseAssets");
const syncAssetsFnNext = releaseAssetsStripped.indexOf("\nfunction ", syncAssetsFnStart);
const syncAssetsFnEnd =
  syncAssetsFnNext === -1 ? releaseAssetsStripped.length : syncAssetsFnNext;
assert.ok(syncAssetsFnStart !== -1 && syncAssetsFnEnd > syncAssetsFnStart);
const syncAssetsCode = releaseAssetsStripped.slice(syncAssetsFnStart, syncAssetsFnEnd);

runAddedPins("fresh stage publication order", () => {
  const stagedFilesCheck = runtimeScriptStripped.indexOf("Test-StagedFilesAgainstTrustedManifest -Root $temporaryRoot");
  const stageManifestWrite = runtimeScriptStripped.indexOf("$temporaryStageManifestPath = Write-StageManifest -Root $temporaryRoot");
  const stageMarkerWrite = runtimeScriptStripped.indexOf(
    'Write-Utf8WithoutBom -Path (Join-Path $temporaryRoot ".verified-lock")',
  );
  const stagePublish = runtimeScriptStripped.indexOf(
    "Move-Item -LiteralPath $stageContext.TemporaryRoot -Destination $stagingRoot",
  );
  assert.ok(stagedFilesCheck >= 0 && stagedFilesCheck < stageManifestWrite);
  assert.ok(stageManifestWrite < stageMarkerWrite && stageMarkerWrite < stagePublish);
  assert.match(runtimeScript, /onnxruntime-win-x64-\*-runtime\.zip/u);
  assert.match(
    runtimeScriptStripped,
    /\$verifiedStagedFiles = Test-StagedFilesAgainstTrustedManifest -Root \$temporaryRoot -TrustedEntries \$Manifest\.stagedFiles/u,
    "fresh staging must capture the trust-anchor verification result for stage-manifest reuse",
  );
  assert.match(
    runtimeScriptStripped,
    /Write-StageManifest -Root \$temporaryRoot -KnownFiles \$verifiedStagedFiles/u,
    "the stage manifest must reuse the hashes the trust-anchor verification already computed",
  );
});

runAddedPins("manifest serialization and git output guards", () => {
  const stageManifestContentStart = runtimeScriptStripped.indexOf("function Get-StageManifestContent");
  const stageManifestContentEnd = runtimeScriptStripped.indexOf("function Write-StageManifest");
  assert.ok(stageManifestContentStart !== -1 && stageManifestContentEnd > stageManifestContentStart);
  const stageManifestContentCode = runtimeScriptStripped.slice(stageManifestContentStart, stageManifestContentEnd);
  assert.match(
    stageManifestContentCode,
    /throw "Stage manifest could not be serialized \(\$\(\$_\.Exception\.Message\)\)\."/u,
    "Get-StageManifestContent's serializer throw must preserve the exception cause without a false ~2 MB cap",
  );
  const testStageManifestStart = runtimeScriptStripped.indexOf("function Test-StageManifest");
  const testStageManifestEnd = runtimeScriptStripped.indexOf("function Find-ComponentArchive");
  assert.ok(testStageManifestStart !== -1 && testStageManifestEnd > testStageManifestStart);
  const testStageManifestCode = runtimeScriptStripped.slice(testStageManifestStart, testStageManifestEnd);
  assert.doesNotMatch(
    testStageManifestCode,
    /~2 MB|2MB/u,
    "Test-StageManifest must not warn about or refuse on a false ~2 MB size cap",
  );
  assert.equal(
    (testStageManifestCode.match(/\.Replace\('\\', '\/'\)/gu) || []).length,
    2,
    "Test-StageManifest must normalize both the trusted and cached manifest paths to forward slashes (exactly the two dictionary-loop sites)",
  );
  assert.match(
    releaseManifestReaderCode,
    /throw "Windows runtime manifest could not be parsed \(\$\(\$_\.Exception\.Message\)\)\."/u,
    "Read-CompatibleRuntimeManifest's parse throw must preserve the exception cause without a false ~2 MB cap",
  );
  assert.match(
    syncAssetsCode,
    /throw "Windows runtime manifest could not be parsed \(\$\(\$_\.Exception\.Message\)\)\."/u,
    "the transport's manifest parse must preserve the exception cause without a false ~2 MB cap",
  );
  assert.match(runtimeScriptStripped, /\$files = @\(if \(@\(\$KnownFiles\)\.Count -gt 0\)/u);
  assert.match(runtimeScriptStripped, /\$verifiedEntries = \[System\.Collections\.Generic\.List\[object\]\]::new\(\)/u);
  const getGitOutputStart = runtimeScriptStripped.indexOf("function Get-GitOutput");
  const getGitOutputEnd = runtimeScriptStripped.indexOf("function Get-SuperprojectGitlinkCommit");
  assert.ok(getGitOutputStart !== -1 && getGitOutputEnd > getGitOutputStart);
  assert.match(
    runtimeScriptStripped.slice(getGitOutputStart, getGitOutputEnd),
    /return \(\(\$output \| Where-Object \{ \$_ -is \[string\] \}\) -join/u,
    "Get-GitOutput's parsed value must be built from the stderr-stripped filter (statement-anchored)",
  );
  const superprojectStart = runtimeScriptStripped.indexOf("function Get-SuperprojectGitlinkCommit");
  const superprojectEnd = runtimeScriptStripped.indexOf("function Assert-RuntimeTrackedFilesClean");
  assert.ok(superprojectStart !== -1 && superprojectEnd > superprojectStart);
  assert.match(
    runtimeScriptStripped.slice(superprojectStart, superprojectEnd),
    /\$line = \(\(\$output \| Where-Object \{ \$_ -is \[string\] \}\) -join/u,
    "Get-SuperprojectGitlinkCommit's parsed line must be built from the stderr-stripped filter (statement-anchored)",
  );
  assert.match(
    initScriptStripped,
    /\$line = \(\(\$lines \| Where-Object \{ \$_ -is \[string\] \}\) -join "`n"\)\.Trim\(\)/u,
    "the gitlink parser must strip stderr ErrorRecords at the parse site",
  );
  assert.match(
    initScriptStripped,
    /\$ErrorActionPreference = 'Continue'\r?\n {4}\$output = @\(& git -C \$runtimeRoot rev-parse HEAD 2>\$null\)/u,
    "the current-commit probe must run inside a Continue window so benign git stderr cannot abort the empty-commit fallback",
  );
});
assert.match(runtimeScript, /vcRedist\.minimumVersion/u);
assert.match(runtimeScript, /System\.Diagnostics\.FileVersionInfo/u);
assert.match(runtimeScript, /\$vcActualVersion -lt \$vcMinimumVersion/u);
assert.match(runtimeScript, /HashSet\[string\]/u);
assert.match(runtimeScript, /Remove-Item -LiteralPath \$bundledAsrModelPath/u);
// The payload tree is retained as part of the stagedFiles lifecycle snapshot:
// the runtime descriptor reads the VC++ redistributable from it, and
// Test-StagedFilesAgainstTrustedManifest would fail a payload-less tree.
assert.match(runtimeScript, /vcRedistRelativePath = "payload\/vc_redist\/VC_redist\.x64\.exe"/u);
assert.doesNotMatch(
  runtimeScript,
  /Remove-Item -LiteralPath \$stageContext\.PayloadRoot/u,
  "the staged payload must stay in place",
);
for (const destination of [
  "runtime/poppler",
  "runtime/pandoc",
  "runtime/tesseract",
  "runtime/python",
  "runtime/node",
  "runtime/onnxruntime",
  "runtime/asr",
  "runtime/7zip",
]) {
  assert.ok(runtimeScript.includes(destination), `runtime overlay must include ${destination}`);
}
assert.doesNotMatch(
  runtimeScript,
  /sensevoice-small-q8\.gguf"\s*=\s*"runtime\/asr/u,
  "download-on-first-use ASR model must not be mapped into the installer",
);
assert.doesNotMatch(runtimeScript, /Stage-NsisBootstrapper/u);
assert.doesNotMatch(initScript, /git lfs pull/u, "payloads must come from the pinned Release transport, not git lfs pull");
assert.doesNotMatch(initScript, /lfs\.storage=/u, "the lfs-storage cache is superseded by release-assets");
assert.match(initScript, /\[switch\]\$OnnxOnly/);
// Pin the set-call, not just the token: the restore line also mentions
// GIT_LFS_SKIP_SMUDGE, so a plain token grep would survive its removal.
assert.match(initScript, /\[Environment\]::SetEnvironmentVariable\("GIT_LFS_SKIP_SMUDGE", "1", "Process"\)/u);
assert.match(initScript, /Join-Path \$resolverCacheRoot "release-assets"/u);
assert.match(initScript, /\. \(Join-Path \$PSScriptRoot "release-assets\.ps1"\)/u);
assert.match(initScriptStripped, /Sync-RuntimeReleaseAssets -RuntimeRoot \$runtimeRoot/u);
assert.match(initScriptStripped, /-Lock \$runtimeLock -Commit \$expectedCommit/u);
assert.match(releaseAssetsScript, /component -ceq 'onnxruntime'/u);
assert.match(initScript, /pinvou3-windows-runtime-\$cacheSchema-\$expectedCommit/);
assert.match(
  initScript,
  /\$lockSha256\.Substring\(0, 16\)/u,
  "the Jenkins cache key must embed the lock content hash so lock changes invalidate it",
);
assert.match(initScript, /Get-RuntimeLockSha256/);
assert.match(initScript, /Enter-RuntimeResolverLock/);
assert.match(
  initScript,
  /\$cacheSchema = "v6"/u,
  "the cache schema literal must stay pinned so a bump is a conscious, reviewed edit",
);
assert.ok(
  initScript.includes('$resolverLockPath = Join-Path $resolverCacheRoot ".resolver.lock"') &&
    runtimeScript.includes('$resolverLockPath = Join-Path $stagingParent ".resolver.lock"'),
  "submodule initialization and runtime staging must share the same workspace lock",
);
assert.ok(
  initScript.includes(
    '$resolverCacheRoot = Join-Path $repoRoot "pinvou3-app\\src-tauri\\target\\windows-runtime"',
  ) && runtimeScript.includes('$stagingParent = Join-Path $tauriRoot "target\\windows-runtime"'),
  "the two scripts' lock-directory derivations must stay identical, not just the lock file name",
);
assert.match(
  runtimeScript,
  /\$sourceVerificationMarkerPath = Join-Path \$stagingParent "\.verified-lock"/u,
);
assert.match(
  runtimeScript,
  /Get-CachedVerifiedManifest -VerifyContent:\(\$Mode -eq "Validate"\)/u,
  "Stage may trust cached source metadata; Validate must re-hash the locked content",
);
assert.ok(
  runtimeScript.includes(
    "if ($VerifyContent -and (Get-Sha256 -Path $sourcePath) -ne [string]$entry.sha256)",
  ),
  "the Validate-mode content re-hash guard must stay inside Get-CachedVerifiedManifest, not just at its call site",
);
// The size-only cache is safe only while the cached path re-runs the full
// runtime identity check itself (marker match alone must never authorize
// per-file sizes), and a vanished checkout must decline to the full path so
// the actionable "not initialized" message survives the cache. Pin the call
// ordering inside Get-CachedVerifiedManifest's own body; removing either the
// checkout guard or the identity re-check there must fail here loudly.
const cachedFnStart = runtimeScript.indexOf("function Get-CachedVerifiedManifest");
const cachedMarkerIdx = runtimeScript.indexOf(
  "Test-VerificationMarker -Path $sourceVerificationMarkerPath",
  cachedFnStart,
);
const cachedCheckoutIdx = runtimeScript.indexOf(
  "Test-Path -LiteralPath $RuntimeRoot -PathType Container",
  cachedFnStart,
);
const cachedIdentityIdx = runtimeScript.indexOf("Assert-RuntimeIdentity", cachedFnStart);
const cachedSizeIdx = runtimeScript.indexOf(
  "$sourcePath).Length -ne [long]$entry.bytes",
  cachedFnStart,
);
assert.ok(
  cachedFnStart !== -1 &&
    cachedMarkerIdx > cachedFnStart &&
    cachedCheckoutIdx > cachedMarkerIdx &&
    cachedIdentityIdx > cachedCheckoutIdx &&
    cachedSizeIdx > cachedIdentityIdx,
  "the cached path must decline to the full path when the checkout is gone and re-run the runtime identity check between the marker check and the per-file size loop, not trust sizes on the marker alone",
);
assert.ok(
  runtimeScript.includes("param([int]$TimeoutSeconds = 120)") &&
    initScript.includes("param([int]$TimeoutSeconds = 120)"),
  "both lock holders must keep the same default 120s waiter timeout (the documented fail-and-retry contract)",
);
assert.match(
  runtimeScriptStripped,
  /^\$resolverLock = Enter-ResolverLock$/mu,
  "the lock call site must invoke the shared 120s default (no per-call -TimeoutSeconds override); a block-commented acquisition must not leave the resolver running unlocked",
);
assert.match(
  initScriptStripped,
  /^\$resolverLock = Enter-RuntimeResolverLock$/mu,
  "the lock call site must invoke the shared 120s default (no per-call -TimeoutSeconds override); a block-commented acquisition must not leave init running unlocked",
);
assert.equal(
  (runtimeScript.match(/Write-Utf8Atomically -Path \$sourceVerificationMarkerPath/gu) || []).length,
  2,
  "the workspace source-metadata marker must be rewritten on both the full-verify and the cached-rebuild paths",
);
assert.match(runtimeScript, /Write-Utf8Atomically -Path \$runtimeDescriptorPath/u);
assert.match(runtimeScript, /Write-Utf8Atomically -Path \$generatedConfigPath/u);
assert.match(
  runtimeScript,
  /Write-Utf8Atomically -Path \$onnxDevDescriptorPath/u,
  "the ONNX dev descriptor is shared-visibility state and must be written atomically",
);
const atomicFnStart = runtimeScript.indexOf("function Write-Utf8Atomically");
const atomicFnEnd = runtimeScript.indexOf("\nfunction ", atomicFnStart);
assert.ok(atomicFnStart !== -1 && atomicFnEnd > atomicFnStart);
const atomicFnCode = runtimeScriptStripped.slice(atomicFnStart, atomicFnEnd);
assert.match(
  atomicFnCode,
  /^\s*if \(Test-Path -LiteralPath \$Path -PathType Leaf\) \{$/mu,
  "the atomic writer must branch on an existing destination",
);
assert.match(
  atomicFnCode,
  /^\s*\[System\.IO\.File\]::Replace\(\$temporaryPath, \$Path, \[NullString\]::Value\)$/mu,
  "an existing destination must be swapped in via File.Replace (atomic ReplaceFile) with a real null backup (PowerShell coerces a plain $null argument to an empty string, which Replace would resolve as the backup path), because Move-Item -Force deletes the destination before the rename and the unlocked descriptor readers in scripts/tauri/windows-runtime.js would observe the file missing",
);
assert.match(
  atomicFnCode,
  /^\s*\[System\.IO\.File\]::Move\(\$temporaryPath, \$Path\)$/mu,
  "a fresh destination must still take the plain move path (File.Replace requires an existing destination)",
);
assert.doesNotMatch(
  atomicFnCode,
  /Move-Item/,
  "no delete-before-move primitive may re-enter the atomic writer",
);
assert.match(
  runtimeManifestHarness,
  /\. \(Join-Path \$PSScriptRoot "resolve-runtime\.ps1"\) -ImportFunctionsOnly/u,
  "the manifest harness must import the resolver functions to exercise Write-Utf8Atomically behaviorally",
);
assert.match(
  runtimeManifestHarness,
  /foreach \(\$generation in @\("second", "third"\)\)/u,
  "the manifest harness must exercise repeated atomic replacement (the re-stage path), not only first creation",
);
assert.match(
  runtimeManifestHarness,
  /Assert-Throws -Name "atomic replace under a sharing reader"/u,
  "the manifest harness must prove a failed atomic replacement preserves the previous descriptor",
);
// The schema-1 pass-through in the harness exercises the legacy-tolerant
// Assert-WindowsRuntimeStagedFiles* helpers; production staging and reuse
// read the trusted manifest only through Read-CompatibleRuntimeManifest, so
// the harness must pin that reader's schema-2 requirement behaviorally:
// a manifest shape the legacy helpers still accept must fail closed there.
assert.match(
  runtimeManifestHarness,
  /Read-CompatibleRuntimeManifest -ManifestPath \$readerManifestPath/u,
  "the manifest harness must exercise the production manifest reader (Read-CompatibleRuntimeManifest), not only the legacy tolerant staged-files helpers",
);
assert.match(
  runtimeManifestHarness,
  /reader rejects legacy schema1/u,
  "the manifest harness must pin that the production reader rejects the legacy schema-1 shape its helper coverage still accepts",
);
assert.match(initScript, /\$previousErrorActionPreference = \$ErrorActionPreference/);
assert.match(initScript, /\$ErrorActionPreference = "Continue"/);
assert.match(initScript, /\$exitCode = \$LASTEXITCODE/);
assert.match(initScript, /\$ErrorActionPreference = \$previousErrorActionPreference/);
assert.match(initScript, /if \(\$exitCode -ne 0\)/);

runAddedPins("release download integrity and cache publication", () => {
  // Strip comments first: the indexOf chain and the whole-file /latest\//
  // refusal must be satisfied by statements, never by a commented copy of
  // them (a stray prose "latest/" must not trip the negative pin either).
  const releaseAssetsCode = stripPsComments(releaseAssetsScript);
  const syncFn = releaseAssetsCode.slice(releaseAssetsCode.indexOf("function Sync-RuntimeReleaseAssets"));
  assert.match(syncFn, /manifest SHA256 differs from the parent lock; no assets were downloaded/u);
  assert.match(syncFn, /Pinned runtime Release asset size\/SHA256 mismatch/u);
  assert.match(releaseAssetsCode, /if \(\$ExpectedBytes -le 0 -or \$ExpectedBytes -ge 2GB\)/u);
  assert.match(releaseAssetsCode, /'runtime-' \+ \$Commit/u);
  assert.doesNotMatch(releaseAssetsCode, /latest\//u);
  assert.doesNotMatch(releaseAssetsStripped, /releases\/latest/u);
  assert.match(releaseAssetsCode, /function Move-RuntimeReleaseFile/u);
  assert.match(releaseAssetsCode, /\[IO\.File\]::Replace\(\$sourceExt, \$destExt/u);
  const cacheCopy = releaseAssetsCode.indexOf("[IO.File]::Copy((Get-ReleaseExtendedPath $cached), (Get-ReleaseExtendedPath $temporary), $false)");
  const cacheReVerify = releaseAssetsCode.indexOf(
    "Test-RuntimeReleaseFile -Path $temporary -Entry $entry)) { throw 'Runtime cache changed while copying.' }",
  );
  const cachePublish = releaseAssetsCode.indexOf(
    "Move-RuntimeReleaseFile -Temporary $temporary -Destination $target",
  );
  assert.ok(cacheCopy >= 0 && cacheCopy < cacheReVerify && cacheReVerify < cachePublish);
});

runAddedPins("manifest lock gate and validation loop", () => {
  const manifestGateStart = syncAssetsCode.indexOf(
    "if (-not [IO.File]::Exists((Get-ReleaseExtendedPath $manifestPath)) -or",
  );
  const manifestGateThrow = syncAssetsCode.indexOf(
    "throw 'Runtime manifest SHA256 differs from the parent lock; no assets were downloaded.'",
    manifestGateStart,
  );
  const manifestGateEnd = syncAssetsCode.indexOf("\n", manifestGateThrow);
  assert.ok(
    manifestGateStart !== -1 &&
      manifestGateThrow > manifestGateStart &&
      manifestGateEnd > manifestGateThrow,
    "the manifest-vs-lock hash gate anchors must resolve inside Sync-RuntimeReleaseAssets",
  );
  assert.match(
    syncAssetsCode.slice(manifestGateStart, manifestGateEnd),
    /if \(-not \[IO\.File\]::Exists\(\(Get-ReleaseExtendedPath \$manifestPath\)\) -or\s*\(Get-ReleaseSha256 -Path \$manifestPath\) -cne \[string\]\$Lock\.manifest\.sha256\) \{\s*throw 'Runtime manifest SHA256 differs from the parent lock; no assets were downloaded\.'/u,
    "the manifest-vs-lock hash gate must reach its throw through both existence and hash legs",
  );
  const loopInSync = syncAssetsCode.indexOf("foreach ($entry in $entries) {");
  const downloadInSync = syncAssetsCode.indexOf("& $Download ");
  assert.ok(
    loopInSync > manifestGateThrow &&
      downloadInSync > loopInSync &&
      downloadInSync !== -1,
    "the manifest-vs-lock hash gate must run ahead of the entry-validation loop and every download request",
  );
  const syncValidationLoopEnd = syncAssetsCode.indexOf("$tag = 'runtime-' + $Commit");
  assert.ok(syncValidationLoopEnd > loopInSync);
  const syncValidationBody = syncAssetsCode.slice(loopInSync, syncValidationLoopEnd);
  assert.match(syncValidationBody, /\[string\]\$entry\.path -cnotmatch '\^payload\//u);
  assert.match(syncValidationBody, /\[long\]\$entry\.bytes -le 0 -or \[long\]\$entry\.bytes -ge 2GB/u);
  assert.match(
    syncValidationBody,
    /Get-RuntimeReleaseChildPath -Root \$RuntimeRoot -Relative \(\[string\]\$entry\.path\)/u,
  );
  assert.match(syncValidationBody, /Runtime Release asset names must be unique/u);
  assert.match(
    syncAssetsCode,
    /^[^\r\n#]*throw "Downloading pinned runtime Release asset '\$name' failed: \$\(\$_\.Exception\.Message\)"/mu,
    "the download call must wrap failures with the asset name (statement-anchored)",
  );
  assert.match(
    syncAssetsCode,
    /^[^\r\n#]*throw "Materializing pinned runtime Release asset '\$name' failed: \$\(\$_\.Exception\.Message\)"/mu,
    "the materialization step must wrap failures with the asset name (statement-anchored)",
  );
  assert.match(
    syncAssetsCode,
    /^[^\r\n#]*throw "Caching pinned runtime Release asset '\$name' failed: \$\(\$_\.Exception\.Message\)"/mu,
    "the cache move must wrap failures with the asset name (statement-anchored)",
  );
  assert.match(
    releaseAssetsStripped,
    /foreach \(\$entry in \$entries\) \{\s*if \(\[string\]\$entry\.path -cnotmatch '\^payload\/'/u,
    "the pre-download validation loop must iterate the full locked entry set with the payload-identity check as its first body statement",
  );
});

runAddedPins("transport function body guards", () => {
  const verifyFnStart = releaseAssetsStripped.indexOf("function Test-RuntimeReleaseFile");
  const verifyFnEnd = releaseAssetsStripped.indexOf("function Move-RuntimeReleaseFile", verifyFnStart);
  assert.ok(verifyFnStart !== -1 && verifyFnEnd > verifyFnStart);
  const verifyBody = releaseAssetsStripped.slice(verifyFnStart, verifyFnEnd);
  assert.match(verifyBody, /\[IO\.File\]::Exists\(\$extended\)/u);
  assert.match(verifyBody, /Length -ne \[long\]\$Entry\.bytes/u);
  assert.match(verifyBody, /return \(Get-ReleaseSha256 -Path \$Path\) -ceq \[string\]\$Entry\.sha256/u);

  const moveFnStart = releaseAssetsStripped.indexOf("function Move-RuntimeReleaseFile");
  const moveFnEnd = releaseAssetsStripped.indexOf("\nfunction ", moveFnStart);
  assert.ok(moveFnStart !== -1 && moveFnEnd > moveFnStart);
  const moveBodyCode = releaseAssetsStripped.slice(moveFnStart, moveFnEnd);
  assert.match(moveBodyCode, /^\s*if \(\[IO\.File\]::Exists\(\$destExt\)\) \{$/mu);
  assert.match(
    moveBodyCode,
    /^\s*\[IO\.File\]::Replace\(\$sourceExt, \$destExt, \[NullString\]::Value\)$/mu,
  );
  assert.match(
    moveBodyCode,
    /^\s*\[IO\.File\]::Move\(\$sourceExt, \$destExt\)$/mu,
  );
  assert.doesNotMatch(moveBodyCode, /Move-Item/u);

  const childPathStart = releaseAssetsStripped.indexOf("function Get-RuntimeReleaseChildPath");
  const childPathEnd = releaseAssetsStripped.indexOf("function Test-RuntimeReleaseFile");
  assert.ok(childPathStart !== -1 && childPathEnd > childPathStart);
  const childPathCode = releaseAssetsStripped.slice(childPathStart, childPathEnd);
  assert.match(
    childPathCode,
    /\$sep = \[IO\.Path\]::DirectorySeparatorChar\n\s*\$basePrefix = \$base\.TrimEnd\('\\', '\/'\) \+ \$sep/u,
    'the containment base prefix must be built from the lexically-normalized root with an explicit separator',
  );
  assert.match(
    childPathCode,
    /if \(-not \$target\.StartsWith\(\$basePrefix, \[StringComparison\]::OrdinalIgnoreCase\)\) \{\s*throw 'Windows runtime payload must remain inside its owned directory\.'/u,
  );
  assert.match(
    childPathCode,
    /if \(\(\$info\.Attributes -band \[IO\.FileAttributes\]::ReparsePoint\) -ne 0\) \{\s*throw 'Windows runtime payload\/cache paths must not contain reparse points\.'/u,
  );
  assert.doesNotMatch(
    childPathCode,
    /-and \$false|\$false -and|-or \$true|\$true -or/u,
  );
  assert.match(releaseAssetsStripped, /-in @\('', '\.', '\.\.'\)/u);

  const downloadFnHeadStart = releaseAssetsStripped.indexOf("function Write-RuntimeReleaseDownload");
  const downloadFnHeadEnd = releaseAssetsStripped.indexOf("Add-Type -Path", downloadFnHeadStart);
  assert.ok(downloadFnHeadStart !== -1 && downloadFnHeadEnd > downloadFnHeadStart);
  assert.match(
    releaseAssetsStripped.slice(downloadFnHeadStart, downloadFnHeadEnd),
    /if \(\$ExpectedBytes -le 0 -or \$ExpectedBytes -ge 2GB\) \{ throw 'Invalid locked runtime asset size\.' \}/u,
    "the request guard itself must reject 0-byte and >=2GiB expected sizes before any request is issued",
  );

  const downloadLegStart = releaseAssetsStripped.indexOf("& $Download $uri $temporary");
  const downloadLegEnd = releaseAssetsStripped.indexOf(
    "Move-RuntimeReleaseFile -Temporary $temporary -Destination $cached",
  );
  assert.ok(downloadLegStart !== -1 && downloadLegEnd > downloadLegStart);
  assert.match(
    releaseAssetsStripped.slice(downloadLegStart, downloadLegEnd),
    /if \(-not \(Test-RuntimeReleaseFile -Path \$temporary -Entry \$entry\)\) \{\s*throw "Pinned runtime Release asset size\/SHA256 mismatch/u,
    "the downloaded artifact must be size+hash-verified inside its own leg before it enters the cache",
  );

  const allowlistFnStart = releaseAssetsStripped.indexOf("function Assert-RuntimeReleaseUri");
  const allowlistFnEnd = releaseAssetsStripped.indexOf(
    "throw 'Windows runtime downloads require an approved GitHub HTTPS endpoint.'",
  );
  assert.ok(allowlistFnStart !== -1 && allowlistFnEnd > allowlistFnStart);
  const allowlistFn = releaseAssetsStripped.slice(allowlistFnStart, allowlistFnEnd);
  assert.ok(
    allowlistFn.includes("-cne 'https'") &&
      allowlistFn.includes("-not $Uri.IsDefaultPort") &&
      allowlistFn.includes("$Uri.UserInfo"),
    "the allowlist must keep rejecting non-HTTPS, non-default-port, and userinfo-bearing URLs",
  );
  assert.match(
    allowlistFn,
    /-notin @\('github\.com', 'release-assets\.githubusercontent\.com', 'objects\.githubusercontent\.com', 'github-releases\.githubusercontent\.com'\)/u,
    "the endpoint allowlist must stay exactly the four approved GitHub hosts",
  );

  const proxyFnStart = releaseAssetsStripped.indexOf("function Get-RuntimeReleaseProxy");
  const proxyFnEnd = releaseAssetsStripped.indexOf("function New-RuntimeReleaseHttpClient");
  assert.ok(proxyFnStart !== -1 && proxyFnEnd > proxyFnStart);
  assert.match(
    releaseAssetsStripped.slice(proxyFnStart, proxyFnEnd),
    /^[^\r\n#]*-not \[int\]::TryParse\(\$Matches\['port'\], \[ref\]\$number\) -or \$number -gt 65535/mu,
    "NO_PROXY ports must parse through TryParse with a 65535 bound so garbage ports take the ignored-entry warning",
  );
});

runAddedPins("redirect loop and HttpClient settings", () => {
  const releaseAssetsCode = stripPsComments(releaseAssetsScript);
  const redirectLoopStart = releaseAssetsCode.indexOf("for ($redirect = 0; $redirect -le 5; $redirect++)");
  const redirectLoopEnd = releaseAssetsCode.indexOf("throw 'Too many redirects downloading the pinned runtime Release asset.'");
  const perHopAllowlist = releaseAssetsCode.indexOf("Assert-RuntimeReleaseUri -Uri $Uri", redirectLoopStart);
  assert.ok(redirectLoopStart >= 0 && perHopAllowlist > redirectLoopStart && perHopAllowlist < redirectLoopEnd);
  const perHopFetch = releaseAssetsCode.indexOf("$client.GetAsync($Uri", redirectLoopStart);
  assert.ok(
    perHopFetch > perHopAllowlist && perHopFetch < redirectLoopEnd,
    "each hop's URL must be validated before that hop's request is issued",
  );
  assert.match(releaseAssetsCode, /AllowAutoRedirect = \$false/u);
  assert.match(releaseAssetsCode, /\$address\.UserName = ''; \$address\.Password = ''/u);
  assert.match(releaseAssetsCode, /HTTPS_PROXY userinfo contains an invalid percent-escape/u);
  assert.match(releaseAssetsCode, /\$client\.Timeout = \[TimeSpan\]::FromMinutes\(10\)/u);
  assert.match(releaseAssetsCode, /if \(\$Direct\) \{\s*\$handler\.UseProxy = \$false/u);
  assert.match(releaseAssetsCode, /-Direct:\(\$bypassed\)/u);
  assert.match(releaseAssetsCode, /\$bypass = @\(Get-RuntimeReleaseBypassPatterns -Environment \$Environment\)/u);
  assert.match(releaseAssetsCode, /\$proxy\.BypassList = \[string\[\]\]\$bypass/u);
  assert.match(releaseAssetsScript, /\(\?:\/\|\$\)'/u);
  assert.ok(releaseAssetsScript.includes("-replace '^[A-Za-z][A-Za-z0-9+.-]+://', ''"));
  assert.match(releaseAssetsScript, /NO_PROXY entry '\$entry' was ignored/u);
});

runAddedPins("https proxy tunnel selection glue", () => {
  const downloadFnStart = releaseAssetsStripped.indexOf("function Write-RuntimeReleaseDownload");
  const downloadFnEnd = releaseAssetsStripped.indexOf("function Connect-RuntimeReleaseTunnel");
  assert.ok(downloadFnStart !== -1 && downloadFnEnd > downloadFnStart);
  const downloadFn = releaseAssetsStripped.slice(downloadFnStart, downloadFnEnd);
  assert.match(downloadFn, /if \(Test-RuntimeReleaseUseTunnel -Proxy \$proxy -Bypassed \$bypassed\)/u);
  assert.match(downloadFn, /Connect-RuntimeReleaseTunnel -Proxy \$proxy -Target \$Uri/u);
  assert.match(downloadFn, /\$tunnel\.SendRequest\(/u);
  const tunnelPredicateStart = releaseAssetsStripped.indexOf("function Test-RuntimeReleaseUseTunnel");
  const tunnelPredicateEnd = releaseAssetsStripped.indexOf("function Get-ReleaseExtendedPath");
  assert.ok(tunnelPredicateStart !== -1 && tunnelPredicateEnd > tunnelPredicateStart);
  const tunnelPredicate = releaseAssetsStripped.slice(tunnelPredicateStart, tunnelPredicateEnd);
  assert.match(
    tunnelPredicate,
    /\$null -ne \$Proxy -and -not \$bypassed -and \[string\]\$Proxy\.Address\.Scheme -ceq 'https' -and \$PSMajorVersion -lt 6/u,
  );
  assert.match(packageJson.scripts["test:windows-runtime"], /windows_runtime_transport_behavior\.ps1/u);
  assert.match(packageJson.scripts["test:windows-runtime"], /windows_runtime_release_behavior\.ps1/u);

  assert.match(downloadFn, /\$previousTls = \[Net\.ServicePointManager\]::SecurityProtocol/u);
  assert.match(downloadFn, /= \$previousTls -bor \[Net\.SecurityProtocolType\]::Tls12/u);
  assert.match(downloadFn, /\[Net\.ServicePointManager\]::SecurityProtocol = \$previousTls/u);
  assert.match(downloadFn, /\$bypassPatterns = Get-RuntimeReleaseBypassPatterns/u);
  assert.match(downloadFn, /Test-RuntimeReleaseProxyBypass -Patterns \$bypassPatterns -Uri \$Uri/u);
  assert.match(
    downloadFn,
    /New-RuntimeReleaseHttpClient -Proxy \$\(if \(\$null -ne \$proxy -and -not \$bypassed\) \{ \$proxy \} else \{ \$null \}\)/u,
  );
  assert.match(
    downloadFn,
    /Connect-RuntimeReleaseTunnel -Proxy \$proxy -Target \$Uri -Cancellation \$deadline\.Token/u,
  );
  assert.match(
    downloadFn,
    /\$tunnel\.SendRequest\(\$Uri, 'pinvou-windows-runtime\/1', \$deadline\.Token\)/u,
  );
  assert.match(downloadFn, /\$body = \$tunnel\.BodyStream/u);
  assert.match(downloadFn, /\$tunnel\.ContentLength/u);

  const bypassFnStart = releaseAssetsStripped.indexOf("function Test-RuntimeReleaseProxyBypass");
  const bypassFnEnd = releaseAssetsStripped.indexOf("function Connect-RuntimeReleaseTunnel", bypassFnStart);
  assert.ok(bypassFnStart !== -1 && bypassFnEnd > bypassFnStart);
  const bypassFn = releaseAssetsStripped.slice(bypassFnStart, bypassFnEnd);
  assert.match(bypassFn, /'\{0\}:\/\/\{1\}' -f \$Uri\.Scheme, \$Uri\.Host/u);
  assert.match(bypassFn, /\$authority -match \$pattern/u);

  const bypassPatternsFnStart = releaseAssetsStripped.indexOf("function Get-RuntimeReleaseBypassPatterns");
  const bypassPatternsFnEnd = releaseAssetsStripped.indexOf("function Test-RuntimeReleaseProxyBypass", bypassPatternsFnStart);
  assert.ok(bypassPatternsFnStart !== -1 && bypassPatternsFnEnd > bypassPatternsFnStart);
  const bypassPatternsFn = releaseAssetsStripped.slice(bypassPatternsFnStart, bypassPatternsFnEnd);
  assert.match(bypassPatternsFn, /\$Environment\['NO_PROXY'\]/u);
  assert.match(bypassPatternsFn, /return \$bypass/u);
  assert.match(
    releaseAssetsStripped,
    /\$bypass = @\(Get-RuntimeReleaseBypassPatterns -Environment \$Environment\)\s*\r?\n\s*\$proxy\.BypassList = \[string\[\]\]\$bypass/u,
  );

  const tunnelConnectorStart = releaseAssetsStripped.indexOf("function Connect-RuntimeReleaseTunnel");
  const tunnelConnectorEnd = releaseAssetsStripped.indexOf("function Get-RuntimeReleaseChildPath", tunnelConnectorStart);
  assert.ok(tunnelConnectorStart !== -1 && tunnelConnectorEnd > tunnelConnectorStart);
  const tunnelConnectorFn = releaseAssetsStripped.slice(tunnelConnectorStart, tunnelConnectorEnd);
  assert.match(tunnelConnectorFn, /^[ \t]*\$ProxyCertificateValidation = \$null,[ \t]*$/mu);
  assert.match(tunnelConnectorFn, /^[ \t]*\$TargetCertificateValidation = \$null[ \t]*$/mu);
  assert.doesNotMatch(
    tunnelConnectorFn,
    /\$ProxyCertificateValidation\s*=\s*\{|\$TargetCertificateValidation\s*=\s*\{/u,
  );
});

runAddedPins("binding gate lock identity", () => {
  const bindingGateStart = releaseAssetsStripped.indexOf("function Assert-RuntimeReleaseLockIdentity");
  const bindingGateIf = releaseAssetsStripped.indexOf(
    "if ($Commit -cnotmatch '^[a-f0-9]{40}$'",
    bindingGateStart,
  );
  const bindingGateThrow = releaseAssetsStripped.indexOf(
    "throw 'Runtime Release must be bound to the locked GitHub repository and gitlink.'",
    bindingGateIf,
  );
  const bindingGateClose = releaseAssetsStripped.indexOf("\n  }", bindingGateThrow);
  assert.ok(
    bindingGateStart !== -1 &&
      bindingGateIf > bindingGateStart &&
      bindingGateThrow > bindingGateIf &&
      bindingGateClose > bindingGateThrow,
    "the binding-gate anchors must resolve",
  );
  const bindingGate = releaseAssetsStripped.slice(bindingGateIf, bindingGateClose + 4);
  assert.match(
    bindingGate,
    /if \(\$Commit -cnotmatch '\^\[a-f0-9\]\{40\}\$' -or \[string\]\$Lock\.source\.commit -cne \$Commit -or\s*\[string\]\$Lock\.source\.url -cnotmatch '\^https:\/\/github\\\.com\/\(\[A-Za-z0-9_\.-\]\+\/\[A-Za-z0-9_\.-\]\+\)\\\.git\$'\) \{\s*throw 'Runtime Release must be bound to the locked GitHub repository and gitlink\.'/u,
    "the binding gate must reach its throw through all three comparison legs",
  );
  assert.doesNotMatch(
    bindingGate,
    /-and \$false|\$false -and|-or \$true|\$true -or/u,
  );
  const repositoryAssign = releaseAssetsStripped.indexOf("$repository = $Matches[1]", bindingGateClose);
  assert.ok(repositoryAssign > bindingGateClose + 4);
  assert.match(releaseAssetsStripped.slice(bindingGateClose + 4, repositoryAssign), /^\s*$/u);
});

runAddedPins("streaming body and C# tunnel safeguards", () => {
  const releaseBodyCode = stripCsComments(runtimeReleaseBody);
  const releaseTunnelCode = stripCsComments(runtimeReleaseTunnel);
  assert.match(releaseBodyCode, />= 2L \* 1024 \* 1024 \* 1024\)/u);
  assert.match(releaseBodyCode, /input\.Dispose\(\);/u);
  assert.match(releaseBodyCode, /expectedBytes - total \+ 1/u);
  assert.match(releaseBodyCode, /Runtime Release body exceeds the locked size/u);
  assert.match(releaseBodyCode, /Runtime Release body differs from the locked size/u);
  assert.match(releaseTunnelCode, /new SslStream\(connection\.GetStream\(\), false, proxyValidation\)/u);
  assert.match(releaseTunnelCode, /new SslStream\(proxyTls, false, targetValidation\)/u);
  assert.match(releaseTunnelCode, /Append\("CONNECT "\)\.Append\(authority\)/u);
  assert.match(releaseTunnelCode, /"Proxy-Authorization: Basic "/u);
  assert.ok((releaseTunnelCode.match(/SslProtocols\.Tls12/gu) || []).length >= 2);
  assert.match(releaseTunnelCode, /HeadLimitBytes = 64 \* 1024/u);
  assert.match(releaseTunnelCode, /code < 200 \|\| code >= 300/u);
  assert.match(releaseTunnelCode, /new TcpClient\(candidates\[index\]\.AddressFamily\)/u);
  assert.match(
    releaseBodyCode,
    /if \(expectedBytes <= 0 \|\| expectedBytes >= 2L \* 1024 \* 1024 \* 1024\)\s*throw new ArgumentOutOfRangeException\("expectedBytes"\)/u,
    "the C# streaming copy must reject a non-positive or out-of-range expectedBytes by throwing",
  );
  assert.match(releaseBodyCode, /cancellation\.Register\(delegate \{[\s\S]*?input\.Dispose\(\);/u);
  assert.match(
    releaseTunnelCode,
    /Append\("GET "\)\.Append\(target\.PathAndQuery\)\.Append\(" HTTP\/1\.1/u,
  );
  assert.match(runtimeReleaseTunnelStripped, /Append\("Connection: close\\r\\n"\)/u);
  const sendRequestStart = runtimeReleaseTunnelStripped.indexOf("public int SendRequest");
  const sendRequestEnd = runtimeReleaseTunnelStripped.indexOf("private int ParseResponseHead", sendRequestStart);
  assert.ok(sendRequestStart !== -1 && sendRequestEnd > sendRequestStart);
  const sendRequestFn = runtimeReleaseTunnelStripped.slice(sendRequestStart, sendRequestEnd);
  assert.match(sendRequestFn, /cancellation\.Register\(delegate/u);
  assert.match(sendRequestFn, /guard\.Dispose\(\)/u);
  assert.match(sendRequestFn, /catch \(IOException\)[\s\S]*?cancellation\.ThrowIfCancellationRequested\(\);/u);
});

assert.match(runtimeWrapper, /runtime-descriptor\.json/);
assert.match(runtimeWrapper, /cleanupLegacyWindowsNodeStaging/);
assert.match(runtimeWrapper, /download-on-first-use/);
assert.match(runtimeWrapper, /onnxRuntimeDylib/);
assert.match(runtimeWrapper, /stageWindowsOnnxRuntime/);
assert.match(onnxRuntimeScript, /-Mode StageOnnx/);
assert.match(runtimeScript, /Get-VerifiedOnnxManifest/);
assert.match(runtimeScript, /Stage-OnnxRuntime/);
assert.match(onnxRuntimeSmoke, /LoadLibraryEx/);
assert.match(onnxRuntimeSmoke, /OrtGetApiBase/);
assert.match(releaseWorkflow, /npm run runtime:windows:onnx-smoke/);
assert.match(installerAdapter, /bundleTargets\.includes\("nsis"\)/);
assert.equal(
  windowsConfig.bundle.windows.nsis.installerHooks,
  "packaging/windows/nsis/installer-hooks.nsh",
);
assert.match(installerHook, /!macro NSIS_HOOK_PREINSTALL/);
assert.match(installerHook, /VC_redist\.x64\.exe/);
assert.match(
  installerHook,
  /!define PINVOU_HOOKS_DIR "\$\{__FILEDIR__\}"/,
  "hook macro bodies must anchor the hooks directory at file level: ${__FILEDIR__} inside !macro keeps the insertion-site value",
);
assert.match(
  installerHook,
  /\$\{PINVOU_HOOKS_DIR\}\\\.\.\\\.\.\\\.\.\\target\\windows-runtime\\nsis\\vc_redist/,
  "vc_redist is staged to src-tauri\\target\\windows-runtime\\nsis by windows-installer.js",
);
assert.doesNotMatch(
  installerHook,
  /File "[^"]*\$\{__FILEDIR__\}/,
  "File sources must go through ${PINVOU_HOOKS_DIR}, not the macro insertion-site ${__FILEDIR__}",
);
assert.match(installerHook, /\/install \/quiet \/norestart/);
assert.match(installerHook, /pinvou-vcredist-temp-preflight\.ps1/);
assert.match(
  installerHook,
  /\$\{PINVOU_HOOKS_DIR\}\\\.\.\\\.\.\\\.\.\\packaging\\windows\\nsis\\vcredist-temp-preflight\.ps1/,
  "hook-packed scripts must resolve against src-tauri (both hook dirs sit three levels below it)",
);
assert.doesNotMatch(
  installerHook,
  /\$\{PINVOU_HOOKS_DIR\}\\\.\.\\\.\.\\\.\.\\\.\.\\packaging/,
);
assert.ok(
  installerHook.includes("pinvou-vcredist-temp-preflight.ps1") &&
    installerHook.indexOf("pinvou-vcredist-temp-preflight.ps1") <
      installerHook.indexOf('ExecWait \'"$PLUGINSDIR\\VC_redist.x64.exe"'),
  "Windows Installer temp preflight must run before VC++ starts",
);
assert.match(installerHook, /SetEnvironmentVariableW\(w "TEMP", w "\$WINDIR\\Temp"\)/);
assert.ok(
  installerHook.includes('SetEnvironmentVariableW(w "TEMP", w "$WINDIR\\Temp")') &&
    installerHook.indexOf('SetEnvironmentVariableW(w "TEMP", w "$WINDIR\\Temp")') <
      installerHook.indexOf('ExecWait \'"$PLUGINSDIR\\VC_redist.x64.exe"'),
  "the TEMP/TMP override must be applied before the VC++ bundle starts",
);
assert.match(
  installerHook,
  /nsExec::ExecToStack 'powershell -NoProfile -ExecutionPolicy Bypass -File/,
  "the preflight must run without a profile and with an explicit execution-policy bypass",
);
assert.match(installerHook, /IntCmp \$5 1632 pinvou_vc_redist_temp_failed/);
assert.match(installerHook, /IntCmp \$5 -2147023264 pinvou_vc_redist_temp_failed/);
assert.match(installerHook, /Pinvou3-vcredist\.log/);
for (const recoveryHint of [
  "释放系统盘空间",
  "检查系统临时目录权限",
  "重启 Windows 后重试",
  "日志：$WINDIR\\Temp\\Pinvou3-vcredist.log",
]) {
  assert.ok(
    installerHook.includes(recoveryHint),
    `temp-dir failure guidance must include: ${recoveryHint}`,
  );
}
assert.match(
  vcRedistTempPreflight,
  /if \(-not \$SkipMachineEnvironment -and -not \(Test-Administrator\)\)[\s\S]*?Ensure-SystemDirectory -Path \$windowsTempPath/,
  "preflight must verify it runs elevated before touching machine ACLs",
);
assert.match(
  vcRedistTempPreflight,
  /Join-Path \$windowsRootPath "Temp"/,
  "preflight must target the Windows temporary directory",
);
assert.match(
  vcRedistTempPreflight,
  /Join-Path \$windowsRootPath "Installer"/,
  "preflight must target the Windows Installer directory",
);
assert.match(
  vcRedistTempPreflight,
  /S-1-5-18/,
  "SYSTEM must keep access to the repaired directories",
);
assert.match(
  vcRedistTempPreflight,
  /S-1-5-32-544/,
  "Administrators must keep access to the repaired directories",
);
// SID constants alone are not a behavior pin: require the full grant chain
// (both SIDs in the applied set, rule granted and written back, every ensured
// directory running the grant) so deleting the ACL repair still fails here.
assert.match(
  vcRedistTempPreflight,
  /\$requiredSids = @\(\$systemSid, \$administratorsSid\)/,
  "SYSTEM and Administrators SIDs must form the required-access set",
);
assert.match(
  vcRedistTempPreflight,
  /\[void\]\$acl\.AddAccessRule\(\$rule\)/,
  "the required-access set must be granted through ACL access rules",
);
assert.match(
  vcRedistTempPreflight,
  /Set-Acl -LiteralPath \$Path -AclObject \$acl/,
  "granted ACL rules must be written back to the repaired directory",
);
assert.match(
  vcRedistTempPreflight,
  /Add-RequiredAccess -Path \$Path/,
  "every ensured system directory must receive the required ACL entries",
);
assert.match(
  vcRedistTempPreflight,
  /Ensure-SystemDirectory -Path \$windowsTempPath/,
  "the Windows temp directory must run the ACL-preserving ensure",
);
assert.match(
  vcRedistTempPreflight,
  /Ensure-SystemDirectory -Path \$windowsInstallerPath -HiddenSystem/,
  "the Windows Installer directory must run the ACL-preserving ensure",
);
assert.match(
  vcRedistTempPreflight,
  /SetEnvironmentVariable\(\$Name, \$FallbackPath, "Machine"\)/,
  "machine TEMP/TMP repair must persist the resolved absolute fallback path",
);
assert.doesNotMatch(
  vcRedistTempPreflight,
  /FallbackValue|%SystemRoot%\\Temp/u,
  "machine TEMP/TMP repair must not persist an unexpanded REG_SZ value",
);
assert.doesNotMatch(
  vcRedistTempPreflight,
  /Remove-Item|RemoveAccessRule|PurgeAccessRules/u,
  "VC++ temp repair must not delete installer cache or existing ACL entries",
);
// PowerShell returns every uncaptured pipeline value from a function, so
// diagnostics written with Write-Output would be concatenated into the repaired
// path. The repaired paths travel through [ref] parameters instead.
assert.match(
  vcRedistTempPreflight,
  /-ResolvedPath \(\[ref\]\$machineTemp\)/u,
  "TEMP repair must return its path separately from diagnostic output",
);
assert.match(
  vcRedistTempPreflight,
  /-ResolvedPath \(\[ref\]\$machineTmp\)/u,
  "TMP repair must return its path separately from diagnostic output",
);
assert.doesNotMatch(
  vcRedistTempPreflight,
  /Write-Output "(?:Repaired|required|Created|Machine|\$Target)/iu,
  "preflight diagnostics must not contaminate PowerShell function return values",
);
runAddedPins("vcredist temp preflight module path", () => {
  assert.match(
    vcRedistTempPreflight,
    /\$systemModulePath = Join-Path \$env:SystemRoot "System32\\WindowsPowerShell\\v1\.0\\Modules"/u,
  );
  assert.doesNotMatch(vcRedistTempPreflight, /Join-Path \$WindowsRoot "System32/u);
});

if (process.platform === "win32") {
  // Run the real script twice against a fake Windows root: the first run
  // creates the directories, the second must be idempotent. Machine-level
  // TEMP/TMP changes are skipped so the smoke never needs elevation.
  const smokeRoot = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-vcredist-preflight-"));
  const fakeWindowsRoot = path.join(smokeRoot, "Windows");
  try {
    for (let attempt = 1; attempt <= 2; attempt += 1) {
      const result = spawnSync(
        "powershell.exe",
        [
          "-NoProfile",
          "-ExecutionPolicy",
          "Bypass",
          "-File",
          vcRedistTempPreflightPath,
          "-WindowsRoot",
          fakeWindowsRoot,
          "-SkipMachineEnvironment",
        ],
        { encoding: "utf8" },
      );
      assert.equal(
        result.status,
        0,
        `VC++ temp preflight attempt ${attempt} failed: ${result.stderr || result.stdout}`,
      );
    }
    assert.ok(fs.statSync(path.join(fakeWindowsRoot, "Temp")).isDirectory());
    assert.ok(fs.statSync(path.join(fakeWindowsRoot, "Installer")).isDirectory());
  } finally {
    fs.rmSync(smokeRoot, { recursive: true, force: true });
  }
} else {
  // Loud skip, matching the house style of registering platform-gated
  // legs instead of bypassing them silently on Linux (the leg can only
  // ever run on the Windows CI lane, which does execute it).
  console.log("    # skipped: the vcredist preflight smoke runs only on win32");
}
for (const [name, version] of [
  ["MAJOR", vcMajor],
  ["MINOR", vcMinor],
  ["BUILD", vcBuild],
  ["REVISION", vcRevision],
]) {
  assert.ok(
    installerHook.includes(`!define PINVOU_VC_REDIST_MIN_${name} ${version}`),
    `NSIS VC++ ${name.toLowerCase()} minimum must match the runtime lock`,
  );
}
for (const registryValue of ["Major", "Minor", "Bld", "Rbld"]) {
  assert.match(
    installerHook,
    new RegExp(`ReadRegDWORD \\$\\d[^\\r\\n]+"${registryValue}"`),
    `NSIS hook must inspect the installed VC++ ${registryValue} value`,
  );
}
assert.match(
  installerHook,
  /IntCmpU \$1 \$\{PINVOU_VC_REDIST_MIN_MAJOR\} pinvou_vc_redist_check_minor pinvou_vc_redist_install pinvou_vc_redist_ready/,
);
assert.match(
  installerHook,
  /IntCmpU \$2 \$\{PINVOU_VC_REDIST_MIN_MINOR\} pinvou_vc_redist_check_build pinvou_vc_redist_install pinvou_vc_redist_ready/,
);
assert.match(
  installerHook,
  /IntCmpU \$3 \$\{PINVOU_VC_REDIST_MIN_BUILD\} pinvou_vc_redist_check_revision pinvou_vc_redist_install pinvou_vc_redist_ready/,
);
assert.match(
  installerHook,
  /IntCmpU \$4 \$\{PINVOU_VC_REDIST_MIN_REVISION\} pinvou_vc_redist_ready pinvou_vc_redist_install pinvou_vc_redist_ready/,
);
assert.match(
  installerHook,
  /ClearErrors\r?\n\s*ExecWait[^\r\n]+\$5\r?\n\s*IfErrors pinvou_vc_redist_exec_failed/,
  "ExecWait errors must be cleared and handled immediately",
);
// The exit-ladder pins carry the full jump targets, not just the compared
// code: a one-letter drift in a target spelling is a makensis-dangling
// label that no CI lane compiles away (no PR lane runs makensis), so the
// prefix-only form cannot catch it.
assert.match(installerHook, /IntCmp \$5 3010 pinvou_vc_redist_reboot 0 0/);
assert.match(installerHook, /IntCmp \$5 1638 pinvou_vc_redist_ready 0 0/);
assert.match(
  installerHook,
  /IntCmp \$5 1641 pinvou_vc_redist_reboot pinvou_vc_redist_exit_failed pinvou_vc_redist_exit_failed/,
);
for (const [label, nextLabel] of [
  ["pinvou_vc_redist_exec_failed", "pinvou_vc_redist_temp_failed"],
  ["pinvou_vc_redist_temp_failed", "pinvou_vc_redist_exit_failed"],
  ["pinvou_vc_redist_exit_failed", "pinvou_vc_redist_reboot"],
]) {
  const start = installerHook.indexOf(`${label}:`);
  const end = installerHook.indexOf(`${nextLabel}:`, start);
  assert.notEqual(start, -1, `NSIS hook must define ${label}`);
  assert.ok(end > start, `${label} must end before ${nextLabel}`);
  const failureBranch = installerHook.slice(start, end);
  assert.match(
    failureBranch,
    /MessageBox[^\r\n]+\/SD IDOK/,
    `${label} must not prompt indefinitely during an unattended install`,
  );
  assert.match(failureBranch, /\r?\n\s*Abort\s*(?:\r?\n|$)/, `${label} must abort the install`);
}

assert.deepEqual(windowsBundleTargets(["build"]), ["msi", "nsis"]);
assert.deepEqual(windowsBundleTargets(["build", "--bundles", "msi"]), ["msi"]);
assert.deepEqual(windowsBundleTargets(["build", "--bundles=nsis"]), ["nsis"]);
assert.ok(
  buildScript.includes("stageWindowsRuntime()") &&
    buildScript.indexOf("stageWindowsRuntime()") <
      buildScript.indexOf("stageWindowsInstaller({"),
  "runtime resolver must run before the installer adapter",
);
assert.match(
  buildScript,
  /isDev && process\.platform === "win32"\s*\?\s*stageWindowsOnnxRuntime\(\)\s*:\s*null/u,
  "Windows dev must stage only the pinned ONNX Runtime before starting Tauri",
);
// Positive anchor: only a build/bundle command may widen into the full
// packaging runtime. A negative "(hasTauriBuildCommand || isDev)" scan would
// also hit the unrelated Windows toolchain-check gate above. The detector
// call is hoisted above the build/dev gate (the door refusal runs on every
// subcommand), and the widened arm reads its single result
// (`? (validatedNsisStaging ? describeWindowsRuntime()
// : stageWindowsRuntime())`), so the anchor pins that expression together
// with the hoisted call feeding it. Round 9: the anchor must also cover the
// outer ternary's fallback arm — stopping at the inner `stageWindowsRuntime()`
// call let a `: null` → `: stageWindowsRuntime()` edit stage the full
// packaging runtime on every platform and subcommand without turning red.
// Anchor the two const declarations individually and compare positions rather
// than joining them with `\s*`, so a comment/blank line inserted between the
// declarations never breaks a purely cosmetic edit while any change to the
// ternary arms (`: null` outer fallback, `describeWindowsRuntime` arm, or the
// hoisted detector call) still fails one of the two anchors.
const validatedStagingDecl = "const validatedNsisStaging = usesValidatedNsisStaging(args);";
const validatedStagingAt = buildScript.indexOf(validatedStagingDecl);
const windowsRuntimeDeclMatch = buildScript.match(
  /const windowsRuntime = hasTauriBuildCommand && process\.platform === "win32"\s*\?\s*\(\s*validatedNsisStaging\s*\?\s*describeWindowsRuntime\(\)\s*:\s*stageWindowsRuntime\(\)\s*\)\s*:\s*null;/u,
);
assert.ok(
  validatedStagingAt >= 0,
  "the hoisted validated-staging detector call must feed windowsRuntime",
);
assert.ok(
  windowsRuntimeDeclMatch
    && windowsRuntimeDeclMatch.index > validatedStagingAt,
  "only a build/bundle command must stage the complete packaging runtime (the outer fallback arm must stay null on every other platform and subcommand), computed from the hoisted detector",
);
assert.match(
  buildScript,
  /ORT_DYLIB_PATH:\s*runtime\.onnxRuntimeDylib/,
  "Windows dev must expose the staged ONNX Runtime to fastembed",
);
assert.ok(
  buildScript.includes("stageWindowsInstaller({") &&
    buildScript.indexOf("stageWindowsInstaller({") <
      buildScript.indexOf("prepareWindowsCodexBridge(windowsBridgeOptions)"),
  "installer resources must be staged before the Bridge and Tauri build",
);
assert.doesNotMatch(
  bridgeScript,
  /WINDOWS_NODE_VERSION|nodejs\.org\/dist|curl\.exe|tar\.exe|runtime\/codex-node/,
  "Codex Bridge must not download or package a private Node copy",
);

const temporaryRoot = fs.mkdtempSync(path.join(os.tmpdir(), "pinvou-nsis-adapter-"));
try {
  const sourcePath = path.join(temporaryRoot, "source", "VC_redist.x64.exe");
  const destinationRoot = path.join(temporaryRoot, "output", "nsis");
  fs.mkdirSync(path.dirname(sourcePath), { recursive: true });
  fs.writeFileSync(sourcePath, "locked-vc-runtime");
  const runtime = {
    vcRedist: {
      sourcePath,
      bytes: fs.statSync(sourcePath).size,
      sha256: crypto.createHash("sha256").update(fs.readFileSync(sourcePath)).digest("hex"),
    },
  };
  assert.equal(
    stageWindowsInstaller({
      platform: "win32",
      bundleTargets: ["msi"],
      runtime,
      destinationRoot,
    }),
    null,
  );
  assert.equal(fs.existsSync(destinationRoot), false);
  const staged = stageWindowsInstaller({
    platform: "win32",
    bundleTargets: ["nsis"],
    runtime,
    destinationRoot,
  });
  assert.equal(fs.readFileSync(staged.vcRedistPath, "utf8"), "locked-vc-runtime");
  fs.writeFileSync(sourcePath, "tampered-vc-runtime");
  assert.throws(
    () =>
      stageWindowsInstaller({
        platform: "win32",
        bundleTargets: ["nsis"],
        runtime,
        destinationRoot,
      }),
    /指纹不匹配/u,
  );
} finally {
  fs.rmSync(temporaryRoot, { recursive: true, force: true });
}

const windowsBuildJobStart = releaseWorkflow.indexOf("  build-windows-x64:");
const macosBuildJobStart = releaseWorkflow.indexOf(
  "  build-macos-universal:",
);
assert.ok(windowsBuildJobStart >= 0);
assert.ok(macosBuildJobStart > windowsBuildJobStart);

const windowsBuildJob = releaseWorkflow.slice(
  windowsBuildJobStart,
  macosBuildJobStart,
);
const windowsPrValidationStart = prWorkflow.indexOf(
  "  windows-codex-runtime-test:",
);
const macosPrValidationStart = prWorkflow.indexOf(
  "  macos-codex-runtime-test:",
);
assert.ok(windowsPrValidationStart >= 0);
assert.ok(macosPrValidationStart > windowsPrValidationStart);
const prValidationJob = prWorkflow.slice(
  windowsPrValidationStart,
  macosPrValidationStart,
);
// $-anchored: `test:windows-runtime-manifest` shares the prefix, and an
// unanchored match cannot tell the two steps apart.
assert.match(prValidationJob, /npm --prefix pinvou3-app run test:windows-runtime$/m);
// Round 9: $-anchored like the windows-runtime pin above — a future step
// sharing the `test:codex-acp-windows-runtime` prefix (a `-cache` sibling,
// for example) would otherwise satisfy this pin while never running the
// suite itself.
assert.match(
  prValidationJob,
  /npm --prefix pinvou3-app run test:codex-acp-windows-runtime$/m,
);
assert.doesNotMatch(
  prValidationJob,
  /PINVOU3_WINDOWS_RUNTIME_TOKEN|secrets\./,
  "PR validation must never reference private credentials",
);

assert.match(windowsBuildJob, /github\.ref == 'refs\/heads\/main'/);
assert.match(windowsBuildJob, /environment:\s*\n\s*name: windows-release/);
assert.match(windowsBuildJob, /persist-credentials:\s*false/);
assert.doesNotMatch(
  windowsBuildJob,
  /PINVOU3_WINDOWS_RUNTIME_TOKEN|secrets\./,
  "public Windows runtime builds must not depend on cross-repository credentials",
);
assert.match(windowsBuildJob, /npm run runtime:windows:init/);
// The installer integration test self-skips unless the runtime is staged and
// it is invoked directly with --require-staged-runtime (node --test drops the
// flag); without these pins a dropped or reordered step would make it skip
// silently forever instead of failing.
const windowsInitStep = windowsBuildJob.indexOf("npm run runtime:windows:init");
const windowsStageStep = windowsBuildJob.indexOf("npm run runtime:windows:stage");
const windowsInstallerTestStep = windowsBuildJob.indexOf(
  "npm run test:windows-runtime-installer",
);
assert.ok(
  windowsStageStep > windowsInitStep,
  "the release job must stage the Windows runtime after materializing the submodule",
);
assert.ok(
  windowsInstallerTestStep > windowsStageStep,
  "the installer integration test must run directly, after the runtime is staged",
);
// The npm alias must invoke node directly with the flag: node --test would
// drop --require-staged-runtime and the test would silently skip.
assert.match(
  packageJson.scripts["test:windows-runtime-installer"],
  /node tests\/windows_runtime_installer_integration\.test\.js --require-staged-runtime/u,
);
assert.doesNotMatch(
  windowsBuildJob,
  /runtime-access|available == 'true'|available != 'true'/,
  "protected Windows builds must not fall back to a reduced PR path",
);

assert.doesNotMatch(
  releaseWorkflow,
  /^\s{2}pull_request:/mu,
  "full release packaging must never run automatically for pull requests",
);
assert.match(
  releaseWorkflow,
  /push:\s*\n\s+branches: \[main\]\s*\n\s+paths:\s*\n\s+- 'VERSION'/,
);

for (const triggerPath of [
  ".gitmodules",
  "private-runtimes/windows",
  "pinvou3-app/package-lock.json",
  "pinvou3-app/scripts/tauri/**",
  "pinvou3-app/src-tauri/config/**",
  "pinvou3-app/src-tauri/packaging/**",
  "pinvou3-app/tests/windows_runtime_packaging_contract.test.js",
]) {
  const escapedPath = triggerPath.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
  const occurrences = prWorkflow.match(new RegExp(escapedPath, "gu")) ?? [];
  assert.ok(
    occurrences.length >= 1,
    `${triggerPath} must trigger the lightweight PR contract gate`,
  );
}
assert.match(
  releaseWorkflow,
  /build_required: \$\{\{ steps\.release\.outputs\.build_required \}\}/,
);

runAddedPins("deep-path lexical normalization and cache-root reparse guards", () => {
  const assertFnStart = runtimeScript.indexOf("function Assert-ChildPath");
  const relFnStart = runtimeScript.indexOf("function Get-RelativeStagePath", assertFnStart);
  const shaFnStart = runtimeScript.indexOf("function Get-Sha256", relFnStart);
  assert.ok(assertFnStart >= 0 && relFnStart > assertFnStart && shaFnStart > relFnStart);
  const assertFn = runtimeScript.slice(assertFnStart, relFnStart);
  const relFn = runtimeScript.slice(relFnStart, shaFnStart);
  for (const [label, body, msg] of [
    ["Assert-ChildPath", assertFn, "Refusing to use a path outside the expected root"],
    ["Get-RelativeStagePath", relFn, "Path is outside the Windows runtime staging root"],
  ]) {
    assert.doesNotMatch(
      stripPsComments(body),
      /GetFullPath/u,
      `${label} must not call unprefixed Path.GetFullPath (throws PathTooLongException past MAX_PATH on PS 5.1)`,
    );
    assert.match(body, /ConvertTo-LexicalFullPath \$Root/u, `${label} must lexically normalize its root`);
    assert.match(body, /\$pathFull = ConvertTo-LexicalFullPath/u, `${label} must lexically normalize the child path`);
    assert.ok(
      body.includes('if (-not $pathFull.StartsWith($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) {\n    throw "' + msg + ': $Path"'),
      `${label} must keep its OrdinalIgnoreCase containment check that throws outside-root paths`,
    );
  }

  const releaseChildStart = releaseAssetsScript.indexOf("function Get-RuntimeReleaseChildPath");
  const releaseFileStart = releaseAssetsScript.indexOf("function Test-RuntimeReleaseFile", releaseChildStart);
  assert.ok(releaseChildStart >= 0 && releaseFileStart > releaseChildStart);
  const releaseChildFn = releaseAssetsScript.slice(releaseChildStart, releaseFileStart);
  assert.doesNotMatch(
    stripPsComments(releaseChildFn),
    /GetFullPath|\[IO\.Path\]::GetDirectoryName|Get-Content -LiteralPath/u,
    "Get-RuntimeReleaseChildPath must normalize lexically and walk ancestors without unprefixed path normalization",
  );
  assert.match(releaseChildFn, /\$base = \(ConvertTo-ReleaseLexicalPath \$Root\)/u);
  assert.match(releaseChildFn, /ReparsePoint/u);

  const syncStart = releaseAssetsScript.indexOf("function Sync-RuntimeReleaseAssets");
  const manifestPathIndex = releaseAssetsScript.indexOf("$manifestPath = Get-RuntimeReleaseChildPath", syncStart);
  assert.ok(syncStart >= 0 && manifestPathIndex > syncStart);
  const sweepSlice = releaseAssetsScript.slice(syncStart, manifestPathIndex);
  const rootReparseIndex = sweepSlice.indexOf("DirectoryInfo]::new($cacheRootExt).Attributes -band [IO.FileAttributes]::ReparsePoint");
  const enumIndex = sweepSlice.indexOf("EnumerateFiles($cacheRootExt, '.download-*'");
  assert.ok(
    rootReparseIndex >= 0 && enumIndex > rootReparseIndex,
    "orphan sweep must check $CacheRoot itself for ReparsePoint BEFORE enumerating children",
  );
  assert.match(
    sweepSlice,
    /^[^\r\n#]*\$leaf = \[IO\.Path\]::GetFileName\(\$orphan\)\s*\r?\n\s*if \(\$leaf -cnotmatch '\^\\\.download-\[0-9a-f\]\{32\}\$'\) \{ continue \}/mu,
    "orphan sweep must only match generated lowercase .download-<32hex> file names",
  );
  assert.match(
    releaseAssetsScript,
    /^[^\r\n#]*\$manifestJson = \[IO\.File\]::ReadAllText\(\(Get-ReleaseExtendedPath \$manifestPath\), \[System\.Text\.Encoding\]::UTF8\)/mu,
    "sync must read the runtime manifest through its extended path (statement-anchored)",
  );
});

if (addedPinFailures.length > 0) {
  throw new Error("Added Windows runtime pins failed:\n" + addedPinFailures.join("\n"));
}
console.log("Windows runtime packaging contract: ok");
