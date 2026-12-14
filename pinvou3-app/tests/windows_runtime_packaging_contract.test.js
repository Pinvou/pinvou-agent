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
// The reuse path's own re-validation call sites must stay positionally pinned
// inside Test-VerifiedStageReusable: token presence alone is satisfied by the
// function definitions, and probe-verified deletion of BOTH call sites used to
// keep every assertion green (fake-green reuse of an unverified tree).
const reuseSlice = runtimeScriptStripped.slice(reusableStageStart, freshStageStart);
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
// Pin each verification layer's body separately, so dropping the full-verify
// check or the cached re-validation check flips red independently (a whole
// file occurrence match would survive deleting either single site).
const verifiedManifestStart = runtimeScript.indexOf("function Get-VerifiedManifest");
const verifiedManifestEnd = runtimeScript.indexOf("function Get-VerifiedOnnxManifest");
assert.ok(
  verifiedManifestStart !== -1 && verifiedManifestEnd > verifiedManifestStart,
  "the Get-VerifiedManifest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const verifiedManifestBody = runtimeScriptStripped.slice(
  verifiedManifestStart,
  verifiedManifestEnd,
);
assert.match(
  verifiedManifestBody,
  /if \(\(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entry\.sha256\) \{/u,
  "full verify must re-hash every staged file against the locked manifest on an ungated if-line, not just its size",
);
const cachedVerifiedStart = runtimeScript.indexOf("function Get-CachedVerifiedManifest");
const cachedVerifiedEnd = runtimeScript.indexOf("function Get-StagedRelativePaths");
assert.ok(
  cachedVerifiedStart !== -1 && cachedVerifiedEnd > cachedVerifiedStart,
  "the Get-CachedVerifiedManifest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const cachedVerifiedBody = runtimeScriptStripped.slice(
  cachedVerifiedStart,
  cachedVerifiedEnd,
);
assert.match(
  cachedVerifiedBody,
  /if \(\$VerifyContent -and \(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entry\.sha256\) \{\s*return \$null/u,
  "cached re-validation must re-hash content behind its -VerifyContent gate and reject the entry on mismatch (pinning the if-line alone would let a gutted return fall through as valid)",
);
assert.match(
  verifiedManifestBody,
  /if \(\(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entry\.sha256\) \{\s*throw "Locked Windows runtime file SHA-256 mismatch: \$\(\$entry\.path\)"/u,
  "a detected full-verify mismatch must throw, not merely detect (a logging-only consequence stays fail-open)",
);
// A THIRD Get-Sha256 verification layer exists and was entirely unpinned:
// Get-VerifiedOnnxManifest re-hashes the ONNX Runtime archive before
// Stage-OnnxRuntime trusts it, so deleting its guard or softening its throw
// stayed green while the same mutations on the two pinned layers went red.
const verifiedOnnxStart = runtimeScript.indexOf("function Get-VerifiedOnnxManifest");
const verifiedOnnxEnd = runtimeScript.indexOf("function Get-CachedVerifiedManifest");
assert.ok(
  verifiedOnnxStart !== -1 && verifiedOnnxEnd > verifiedOnnxStart,
  "the Get-VerifiedOnnxManifest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const verifiedOnnxCode = stripPowerShellComments(
  runtimeScript.slice(verifiedOnnxStart, verifiedOnnxEnd),
);
assert.match(
  verifiedOnnxCode,
  /if \(\[long\]\$item\.Length -ne \[long\]\$entries\[0\]\.bytes -or \(Get-Sha256 -Path \$sourcePath\) -ne \[string\]\$entries\[0\]\.sha256\) \{\s*throw "Locked ONNX Runtime archive failed verification: \$sourcePath"/u,
  "the ONNX verification layer must re-hash the archive against the locked manifest and fail closed through its throw (deleting the guard or downgrading the throw to a warning must flip red)",
);
assert.doesNotMatch(
  verifiedOnnxCode,
  /-and \$false|\$false -and|-or \$true|\$true -or/u,
  "the ONNX verification layer must not gain a short-circuit that voids its condition",
);
assert.match(runtimeScript, /\[int\]\$manifest\.schemaVersion -ne 2/u);
// The stagedFiles null gate is the reader's fail-fast guard: without this pin
// the whole gate can be deleted while every other assertion stays green
// (probe-verified), degrading a cheap early failure into a late expensive one.
assert.match(
  runtimeScript,
  /-not \$manifest\.stagedFiles -or\r?\n\s*[@]\(\$manifest\.stagedFiles\)\.Count -eq 0/u,
  "the release-manifest reader must keep its up-front stagedFiles null/empty gate",
);
assert.doesNotMatch(
  runtimeScript,
  /schemaVersion -notin/u,
  "the resolver must reject schema-1 manifests outright (the lock pins the manifest by SHA-256, so dual-schema acceptance is dead tolerance)",
);
// The release-manifest schema gate must stay a single literal comparison: no
// secondary version, no disjunctive escape hatch. (Scoped to this reader —
// other manifest types in the resolver legitimately pin their own versions.)
const releaseManifestReaderStart = runtimeScript.indexOf("function Read-CompatibleRuntimeManifest");
const releaseManifestReaderEnd = runtimeScript.indexOf("function Test-LfsPointer");
assert.ok(
  releaseManifestReaderStart !== -1 && releaseManifestReaderEnd > releaseManifestReaderStart,
  "the Read-CompatibleRuntimeManifest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const releaseManifestReader = runtimeScript.slice(
  releaseManifestReaderStart,
  releaseManifestReaderEnd,
);
// Comment-stripped copy: the gate pins below are statement pins, so a comment
// quoting the gate text (or a block-commented-out gate) must not satisfy them.
const releaseManifestReaderCode = stripPowerShellComments(releaseManifestReader);
assert.match(
  releaseManifestReaderCode,
  /\[int\]\$manifest\.schemaVersion -ne 2/u,
  "the resolver's release-manifest gate must reject any other schema version",
);
assert.match(
  releaseManifestReaderCode,
  /if \(\s*\[int\]\$manifest\.schemaVersion -ne 2 -or\s*\[string\]\$manifest\.target -ne \[string\]\$lock\.target -or\s*-not \$manifest\.stagedFiles -or\s*@\(\$manifest\.stagedFiles\)\.Count -eq 0\s*\)\s*\{\s*throw "Windows runtime submodule manifest schema or target is incompatible\."/u,
  "the resolver's release-manifest gate must reach its throw through the full four-clause condition (a tolerant or short-circuited form leaves the resolver reading a manifest schema it does not understand)",
);
assert.doesNotMatch(
  releaseManifestReader,
  /schemaVersion\s*-\w+\s*1\b/u,
  "the resolver's release-manifest gate must not gain a secondary literal version",
);
// The positive `-ne 2` pin above survives inside a short-circuited condition,
// so `-ne 2 -or $true` keeps every literal pin green while accepting any
// schema. Ban the short-circuit in this reader, exactly as the manifest-hash
// gate, the containment/reparse guards and the binding gate already do.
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
// Same hole on the transport side, scoped to the gate itself so the ban stays
// attributable: the whole-file literal pins above cannot see `-or $true`.
const transportSchemaGateStart = releaseAssetsScript.indexOf(
  "if ([int]$manifest.schemaVersion -ne 2",
);
const transportSchemaGateThrow = releaseAssetsScript.indexOf(
  "throw 'Unsupported runtime Release manifest.'",
  transportSchemaGateStart,
);
const transportSchemaGateEnd = releaseAssetsScript.indexOf(
  "\n",
  transportSchemaGateThrow,
);
assert.ok(
  transportSchemaGateStart !== -1 &&
    transportSchemaGateThrow > transportSchemaGateStart &&
    transportSchemaGateEnd > transportSchemaGateThrow,
  "the transport schema-gate anchors must resolve (a vacuous slice would pass on unrelated copies)",
);
const transportSchemaGate = stripPowerShellComments(
  releaseAssetsScript.slice(transportSchemaGateStart, transportSchemaGateEnd),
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
// The transport and the resolver read the same locked manifest: their schema
// gates must be the same literal, or a one-sided bump makes init and resolve
// disagree (fail-closed, but nothing below forces the two readers to move
// together unless both literals are pinned).
assert.match(
  releaseAssetsStripped,
  /\[int\]\$manifest\.schemaVersion -ne 2/u,
  "the transport must gate the same schemaVersion 2 literal as the resolver's release-manifest reader (a tolerant -notin @(1, 2) form dodges the doesNotMatch above, so only the positive pin closes it, and the gate must survive a block comment)",
);
assert.match(runtimeManifestContract, /Manifest\.stagedFiles/u);
assert.match(runtimeScript, /runtime-manifest-contract\.ps1/u);
assert.match(
  runtimeScript,
  /Test-StagedFilesAgainstTrustedManifest -Root \$temporaryRoot -TrustedEntries \$Manifest\.stagedFiles/u,
  "fresh staging must verify the built tree against the locked stagedFiles manifest before publication",
);
// The resolver's lock gate is strict fail-closed: any schemaVersion other than
// 2 is rejected (the official build's tolerant `-notin @(1, 2)` form is not
// this tree's contract).
assert.match(
  runtimeScript,
  /\[int\]\$lock\.schemaVersion -ne 2 -or \[string\]\$lock\.source\.type -ne "git-submodule"/u,
);
// The resolver never calls Assert-WindowsRuntimeStagedFilesDeclared itself; it
// dot-sources the shared contract and enforces the stagedFiles trust anchor
// through these two calls when verifying a stage.
assert.match(
  runtimeScript,
  /Test-StagedFilesAgainstTrustedManifest -Root \$stagingRoot -TrustedEntries \$Manifest\.stagedFiles/u,
);
assert.match(
  runtimeScript,
  /Test-StageManifest -ManifestPath \$stageManifestPath -TrustedEntries \$Manifest\.stagedFiles/u,
);
assert.match(runtimeManifestContract, /Get-CanonicalWindowsRuntimeManifestPath/u);
assert.match(runtimeManifestContract, /\$null -eq \$Manifest\.stagedFiles/u);
assert.match(runtimeManifestContract, /Dictionary\[string, object\]/u);
assert.match(runtimeManifestContract, /Windows runtime lifecycle contains an extra file/u);
assert.match(runtimeManifestContract, /Windows runtime staged file failed verification/u);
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
const stagedFilesCheck = runtimeScript.indexOf("Test-StagedFilesAgainstTrustedManifest -Root $temporaryRoot");
const stageManifestWrite = runtimeScript.indexOf("$temporaryStageManifestPath = Write-StageManifest -Root $temporaryRoot");
const stageMarkerWrite = runtimeScript.indexOf(
  'Write-Utf8WithoutBom -Path (Join-Path $temporaryRoot ".verified-lock")',
);
const stagePublish = runtimeScript.indexOf(
  "Move-Item -LiteralPath $stageContext.TemporaryRoot -Destination $stagingRoot",
);
assert.ok(stagedFilesCheck >= 0 && stagedFilesCheck < stageManifestWrite);
assert.ok(
  stageManifestWrite < stageMarkerWrite && stagedFilesCheck < stageMarkerWrite,
  "runtime verification must finish before the verified-lock marker is written",
);
assert.ok(
  stageMarkerWrite < stagePublish,
  "the stage manifest and its digest-bound marker must be written before the tree is published to its final staging root",
);
assert.match(
  runtimeScriptStripped,
  /\$verifiedStagedFiles = Test-StagedFilesAgainstTrustedManifest -Root \$temporaryRoot -TrustedEntries \$Manifest\.stagedFiles/u,
  "fresh staging must capture the trust-anchor verification result for stage-manifest reuse (a block-commented capture would silently re-hash or reuse unverified hashes)",
);
assert.match(
  runtimeScriptStripped,
  /Write-StageManifest -Root \$temporaryRoot -KnownFiles \$verifiedStagedFiles/u,
  "the stage manifest must reuse the hashes the trust-anchor verification already computed instead of re-hashing the whole tree",
);
assert.ok(
  [...runtimeScript.matchAll(/JSON cmdlets cap at ~2 MB/gu)].length >= 3,
  "every large-manifest JSON round-trip in the resolver must name the ~2 MB Windows PowerShell 5.1 serializer cap",
);
// Count pins alone cannot attribute which site mutated (a compensating decoy
// phrase keeps the count). Pin each inventory-bearing round-trip inside its
// own function body so per-site removal fails at its own position.
const stageManifestContentStart = runtimeScript.indexOf("function Get-StageManifestContent");
const stageManifestContentEnd = runtimeScript.indexOf("function Write-StageManifest");
assert.ok(
  stageManifestContentStart !== -1 && stageManifestContentEnd > stageManifestContentStart,
  "the Get-StageManifestContent body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail)",
);
const stageManifestContentFn = runtimeScript.slice(
  stageManifestContentStart,
  stageManifestContentEnd,
);
// Statement pins match the comment-stripped body: a comment quoting the throw
// text (or a block-commented-out body) must not satisfy them.
const stageManifestContentCode = stripPowerShellComments(stageManifestContentFn);
assert.match(
  stageManifestContentCode,
  /throw "Stage manifest could not be serialized \(\$\(\$_\.Exception\.Message\)\)\. Windows PowerShell 5\.1's JSON cmdlets cap at ~2 MB/u,
  "Get-StageManifestContent's serializer throw must name the ~2 MB cap (statement-anchored: a comment decoy must not satisfy it)",
);
const testStageManifestStart = runtimeScript.indexOf("function Test-StageManifest");
const testStageManifestEnd = runtimeScript.indexOf("function Find-ComponentArchive");
assert.ok(
  testStageManifestStart !== -1 && testStageManifestEnd > testStageManifestStart,
  "the Test-StageManifest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail)",
);
const testStageManifestFn = runtimeScript.slice(testStageManifestStart, testStageManifestEnd);
const testStageManifestCode = stripPowerShellComments(testStageManifestFn);
assert.match(
  testStageManifestCode,
  /Write-Warning "Stage manifest exceeds the ~2 MB Windows PowerShell 5\.1 JSON cmdlets cap; refusing stage reuse/u,
  "Test-StageManifest's refuse-reuse warning must name the ~2 MB cap (statement-anchored)",
);
// Both manifest path vocabularies must be normalized to forward slashes
// before they become dictionary keys: the trusted snapshot is written with
// forward slashes, so a raw backslash key would decline reuse forever (a
// fail-safe but permanent restage loop). Both loops carry the identical
// normalization statement, so the pin is an exact count on the
// comment-stripped body: a compensating comment decoy is stripped away (the
// raw-slice count used to stay green with one real site deleted), and a
// block-commented-out site drops the count below two.
assert.equal(
  (testStageManifestCode.match(/\.Replace\('\\', '\/'\)/gu) || []).length,
  2,
  "Test-StageManifest must normalize both the trusted and cached manifest paths to forward slashes (exactly the two dictionary-loop sites)",
);
assert.match(
  releaseManifestReaderCode,
  /throw "Windows runtime manifest could not be parsed \(\$\(\$_\.Exception\.Message\)\)\. Windows PowerShell 5\.1's JSON cmdlets cap at ~2 MB/u,
  "Read-CompatibleRuntimeManifest's parse throw must name the ~2 MB cap (statement-anchored)",
);
// The transport's own cap message is statement-anchored like its resolver
// siblings: a whole-file text pin is satisfiable by the explanatory comment
// two lines above the throw, so anchor it to the throw statement inside
// Sync-RuntimeReleaseAssets — only the operator-visible message counts.
const syncAssetsFnStart = releaseAssetsScript.indexOf("function Sync-RuntimeReleaseAssets");
assert.ok(
  syncAssetsFnStart !== -1,
  "the Sync-RuntimeReleaseAssets anchor must resolve (the statement-anchored transport pins below depend on it)",
);
// Sync-RuntimeReleaseAssets is the last top-level function today, so its body
// legitimately runs to EOF — but an unbounded slice-to-EOF lets a never-called
// decoy function appended below it satisfy every statement-anchored pin while
// the real wrappers are gutted. Bound it at the next top-level function.
const syncAssetsFnNext = releaseAssetsScript.indexOf("\nfunction ", syncAssetsFnStart);
const syncAssetsFnEnd =
  syncAssetsFnNext === -1 ? releaseAssetsScript.length : syncAssetsFnNext;
assert.ok(
  syncAssetsFnEnd > syncAssetsFnStart,
  "the Sync-RuntimeReleaseAssets end anchor must resolve (an unresolved end anchor would silently widen the slice to the file tail and let a decoy function satisfy these pins)",
);
const syncAssetsFn = stripPowerShellComments(
  releaseAssetsScript.slice(syncAssetsFnStart, syncAssetsFnEnd),
);
assert.match(
  syncAssetsFn,
  /throw "Windows runtime manifest could not be parsed \(\$\(\$_\.Exception\.Message\)\)\. Windows PowerShell 5\.1's JSON cmdlets cap at ~2 MB\."/u,
  "the transport's manifest parse must name the ~2 MB serializer cap (statement-anchored: the parse comment alone must not satisfy this)",
);
assert.match(
  runtimeScript,
  /\$files = @\(if \(@\(\$KnownFiles\)\.Count -gt 0\)/u,
  "the stage manifest must coerce its files value through @() — an if-statement assignment unrolls a single-element result into a scalar",
);
assert.match(
  runtimeScript,
  /\$verifiedEntries = \[System\.Collections\.Generic\.List\[object\]\]::new\(\)/u,
  "the trust-anchor accumulator must stay a Generic.List — object[] += re-allocates quadratically on staged trees with tens of thousands of files",
);
assert.ok(
  [...runtimeScript.matchAll(/Where-Object \{ \$_ -is \[string\] \}/gu)].length >= 2,
  "resolver git value readers must strip stderr ErrorRecords from the parsed value while keeping them for throw diagnostics",
);
// Same attribution rule as the ~2 MB count: pin each value reader's filter in
// its own function body so a single-site removal (or a compensating decoy)
// fails at the site that lost the guard.
const getGitOutputStart = runtimeScript.indexOf("function Get-GitOutput");
const getGitOutputEnd = runtimeScript.indexOf("function Get-SuperprojectGitlinkCommit");
assert.ok(
  getGitOutputStart !== -1 && getGitOutputEnd > getGitOutputStart,
  "the Get-GitOutput body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail)",
);
const getGitOutputFn = runtimeScript.slice(getGitOutputStart, getGitOutputEnd);
assert.match(
  getGitOutputFn,
  /return \(\(\$output \| Where-Object \{ \$_ -is \[string\] \}\) -join/u,
  "Get-GitOutput's parsed value must be built from the stderr-stripped filter (statement-anchored)",
);
const superprojectStart = runtimeScript.indexOf("function Get-SuperprojectGitlinkCommit");
const superprojectEnd = runtimeScript.indexOf("function Assert-RuntimeTrackedFilesClean");
assert.ok(
  superprojectStart !== -1 && superprojectEnd > superprojectStart,
  "the Get-SuperprojectGitlinkCommit body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail)",
);
const superprojectFn = runtimeScript.slice(superprojectStart, superprojectEnd);
assert.match(
  superprojectFn,
  /\$line = \(\(\$output \| Where-Object \{ \$_ -is \[string\] \}\) -join/u,
  "Get-SuperprojectGitlinkCommit's parsed line must be built from the stderr-stripped filter (statement-anchored)",
);
assert.match(
  initScript,
  /\$line = \(\(\$lines \| Where-Object \{ \$_ -is \[string\] \}\) -join "`n"\)\.Trim\(\)/u,
  "the gitlink parser must strip stderr ErrorRecords at the parse site while Invoke-Git keeps the pinned stderr retention",
);
assert.match(
  initScript,
  /\$ErrorActionPreference = 'Continue'\r?\n {4}\$output = @\(& git -C \$runtimeRoot rev-parse HEAD 2>\$null\)/u,
  "the current-commit probe must run inside a Continue window so benign git stderr cannot abort the empty-commit fallback",
);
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
// The LFS pull transport is gone: the init script must not invoke it (a
// partial re-add would silently bypass the pinned-Release verification).
assert.doesNotMatch(
  initScript,
  /git lfs pull/u,
  "runtime payloads must come from the pinned Release transport, not git lfs pull",
);
assert.doesNotMatch(
  initScript,
  /lfs\.storage=/u,
  "the relocated lfs-storage cache is superseded by the release-assets cache",
);
assert.match(initScript, /\[switch\]\$OnnxOnly/);
// Pin the set-call, not just the token: the restore line also mentions
// GIT_LFS_SKIP_SMUDGE, so a plain token grep would survive its removal.
assert.match(initScript, /\[Environment\]::SetEnvironmentVariable\("GIT_LFS_SKIP_SMUDGE", "1", "Process"\)/u);
// Pin the release-asset cache: verified downloads must land in the resolver
// cache (target\windows-runtime\release-assets), not the submodule git dir.
assert.match(initScript, /Join-Path \$resolverCacheRoot "release-assets"/u);
assert.match(
  initScript,
  /\. \(Join-Path \$PSScriptRoot "release-assets\.ps1"\)/u,
  "the init script must load the Release transport from the same scripts directory",
);
assert.match(
  initScriptStripped,
  /Sync-RuntimeReleaseAssets -RuntimeRoot \$runtimeRoot/u,
  "submodule initialization must materialize payloads through the pinned Release sync (a block-commented sync would silently skip payload materialization)",
);
assert.match(initScriptStripped, /-Lock \$runtimeLock -Commit \$expectedCommit/u);
assert.match(
  releaseAssetsScript,
  /component -ceq 'onnxruntime'/u,
  "the ONNX-only Release sync must select the component-tagged asset",
);
assert.match(runtimeScript, /onnxruntime-win-x64-\*-runtime\.zip/);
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
const atomicFnBody = runtimeScript.slice(atomicFnStart, atomicFnEnd);
// Structure pins match the comment-stripped body: block-commenting the real
// statements out leaves the raw text verbatim (only `<#`/`#>` are added), so
// raw-slice `^\s*` anchors would stay green while the writer is a no-op.
const atomicFnCode = stripPowerShellComments(atomicFnBody);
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
assert.match(initScript, /\$previousErrorActionPreference = \$ErrorActionPreference/);
assert.match(initScript, /\$ErrorActionPreference = "Continue"/);
assert.match(initScript, /\$exitCode = \$LASTEXITCODE/);
assert.match(initScript, /\$ErrorActionPreference = \$previousErrorActionPreference/);
assert.match(initScript, /if \(\$exitCode -ne 0\)/);

// Pinned-Release transport contract (release-assets.ps1 + RuntimeReleaseBody.cs).
assert.match(
  releaseAssetsScript,
  /manifest SHA256 differs from the parent lock; no assets were downloaded/u,
  "the manifest must be verified against the lock before any network request",
);
// The message pin above cannot keep the gate ordered or enforceable. Pin the
// gate's if-condition through its throw over the whole file, so neutering the
// condition (-and $false) or softening the consequence (throw -> warning)
// flips red wherever the gate lives, then pin the *call site* ordering inside
// Sync-RuntimeReleaseAssets: extracting the gate into a helper that is still
// called before the loop is a contract-preserving refactor and must not flip
// red (the throw's text position is not its execution position).
const manifestGateAnchor =
  "if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)";
const manifestGateIf = releaseAssetsScript.indexOf(manifestGateAnchor);
const manifestGateThrow = releaseAssetsScript.indexOf(
  "throw 'Runtime manifest SHA256 differs from the parent lock; no assets were downloaded.'",
  manifestGateIf,
);
const manifestGateEnd = releaseAssetsScript.indexOf("\n", manifestGateThrow);
assert.ok(
  manifestGateIf !== -1 &&
    manifestGateThrow > manifestGateIf &&
    manifestGateEnd > manifestGateThrow,
  "the manifest-vs-lock hash gate anchors must resolve (a vacuous slice would pass on unrelated copies)",
);
const manifestGateBody = releaseAssetsStripped.slice(
  manifestGateIf,
  manifestGateEnd,
);
assert.match(
  manifestGateBody,
  /if \(-not \(Test-Path -LiteralPath \$manifestPath -PathType Leaf\) -or\s*\(Get-FileHash -LiteralPath \$manifestPath -Algorithm SHA256\)\.Hash\.ToLowerInvariant\(\) -cne \[string\]\$Lock\.manifest\.sha256\) \{\s*throw 'Runtime manifest SHA256 differs from the parent lock; no assets were downloaded\.'/u,
  "the manifest-vs-lock hash gate must reach its throw through the full if-condition: a neutered comparison leg or a softened consequence leaves the sync downloading against an unverified manifest",
);
assert.doesNotMatch(
  manifestGateBody,
  /-and \$false|\$false -and|-or \$true|\$true -or/u,
  "the manifest-vs-lock hash gate must not gain a short-circuit that voids its condition",
);
// Whichever top-level function owns the gate, Sync-RuntimeReleaseAssets must
// reach it before the entry-validation loop and before the first request.
const manifestGateOwnerStart = releaseAssetsScript.lastIndexOf(
  "\nfunction ",
  manifestGateIf,
);
const manifestGateOwnerLine = releaseAssetsScript.slice(
  manifestGateOwnerStart + 1,
  releaseAssetsScript.indexOf("\n", manifestGateOwnerStart + 1),
);
const manifestGateOwnerMatch = /^function ([\w-]+)/u.exec(manifestGateOwnerLine);
assert.ok(
  manifestGateOwnerStart !== -1 &&
    manifestGateOwnerStart < manifestGateIf &&
    manifestGateOwnerMatch !== null,
  "the manifest-vs-lock hash gate must live inside a top-level function declaration",
);
const manifestGateOwner = manifestGateOwnerMatch[1];
const syncStart = releaseAssetsScript.indexOf("function Sync-RuntimeReleaseAssets");
const syncNextFn = releaseAssetsScript.indexOf("\nfunction ", syncStart);
// Sync-RuntimeReleaseAssets is the last function in the script today, so its
// body legitimately runs to EOF; a later top-level function must bound it.
const syncEnd = syncNextFn === -1 ? releaseAssetsScript.length : syncNextFn;
assert.ok(
  syncStart !== -1 && syncEnd > syncStart,
  "the Sync-RuntimeReleaseAssets body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail)",
);
const syncBody = releaseAssetsScript.slice(syncStart, syncEnd);
// Code anchors, not the comment above the loop: a comment reword or removal
// must not false-red the ordering pins. The first `foreach ($entry in
// $entries)` in the file is the validation loop (the download loop comes
// after `$tag`); if a future edit moves that header, validationBody's own
// body pins fail loudly instead of silently re-slicing.
const entryValidationLoop = releaseAssetsScript.indexOf(
  "foreach ($entry in $entries) {",
);
const loopInSyncBody = syncBody.indexOf("foreach ($entry in $entries) {");
const downloadInSyncBody = syncBody.indexOf("& $Download ");
// Inline gate: the call site is the if-statement itself. Extracted gate: the
// call site is the invocation of the function that owns it.
const gateCallInSyncBody =
  manifestGateOwner === "Sync-RuntimeReleaseAssets"
    ? syncBody.indexOf(manifestGateAnchor)
    : syncBody.indexOf(`${manifestGateOwner} `);
assert.ok(
  gateCallInSyncBody !== -1 &&
    loopInSyncBody > gateCallInSyncBody &&
    downloadInSyncBody > loopInSyncBody,
  "the manifest-vs-lock hash gate must be reached inside Sync-RuntimeReleaseAssets ahead of the entry-validation loop and every download request (a call relocated behind the loop must flip red)",
);
// (The former comment-text pin — "# Validate the entire file set …" plus a
// two-space indent before the foreach — pinned a production comment, so a
// comment cleanup false-red it while a placeholder collection survived. The
// adjacency pin below carries the substance: the loop header iterating the
// full locked entry set is immediately followed by the payload-identity
// validation, and the ordering pin above keeps it ahead of every download.)
assert.match(
  releaseAssetsScript,
  /Pinned runtime Release asset size\/SHA256 mismatch/u,
  "downloaded assets must re-verify against the locked size and SHA-256",
);
// A download (or materialization) failure must name the asset: the loop
// fetches several multi-GB assets and a bare .NET cancellation/IOException
// message cannot be attributed without the wrapper. Both wrappers are pinned
// statement-anchored inside Sync-RuntimeReleaseAssets — a whole-file text pin
// is satisfiable by a comment carrying the same words, so anchor to the throw
// statements and forbid a comment marker on their lines.
assert.match(
  syncAssetsFn,
  /^[^\r\n#]*throw "Downloading pinned runtime Release asset '\$name' failed: \$\(\$_\.Exception\.Message\)"/mu,
  "the download call must wrap failures with the asset name (statement-anchored: a comment decoy must not satisfy it)",
);
assert.match(
  syncAssetsFn,
  /^[^\r\n#]*throw "Materializing pinned runtime Release asset '\$name' failed: \$\(\$_\.Exception\.Message\)"/mu,
  "the materialization step must wrap failures with the asset name like the download step (statement-anchored)",
);
assert.match(
  syncAssetsFn,
  /^[^\r\n#]*throw "Caching pinned runtime Release asset '\$name' failed: \$\(\$_\.Exception\.Message\)"/mu,
  "the cache move must wrap failures with the asset name like the other per-asset steps (statement-anchored)",
);
// The per-asset verification is the transport's central integrity check: pin
// its body so voiding the comparison (returning a constant) or dropping one
// of its legs is caught, not just its call sites and throw message.
const verifyFnStart = releaseAssetsScript.indexOf("function Test-RuntimeReleaseFile");
const verifyFnEnd = releaseAssetsScript.indexOf("function Move-RuntimeReleaseFile", verifyFnStart);
assert.ok(
  verifyFnStart !== -1 && verifyFnEnd > verifyFnStart,
  "the Test-RuntimeReleaseFile body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const verifyBody = releaseAssetsScript.slice(verifyFnStart, verifyFnEnd);
assert.match(
  verifyBody,
  /Test-Path -LiteralPath \$Path -PathType Leaf/u,
  "the per-asset verifier must start from a leaf-existence gate",
);
assert.match(
  verifyBody,
  /Length -ne \[long\]\$Entry\.bytes/u,
  "the per-asset verifier must compare the file size against the locked byte count",
);
assert.match(
  verifyBody,
  /return \(Get-FileHash -LiteralPath \$Path -Algorithm SHA256\)\.Hash\.ToLowerInvariant\(\) -ceq \[string\]\$Entry\.sha256/u,
  "the per-asset verifier's final decision must be the SHA-256 comparison against the locked manifest hash",
);
assert.match(
  releaseAssetsScript,
  /'runtime-' \+ \$Commit/u,
  "downloads must pin the runtime-<gitlink> tag",
);
assert.doesNotMatch(
  releaseAssetsScript,
  /latest\//u,
  "the transport must never consult a latest-release URL",
);
assert.doesNotMatch(
  releaseAssetsScript,
  /releases\/latest/u,
  "the transport must never construct a bare latest-release URL either",
);
const redirectLoopStart = releaseAssetsScript.indexOf(
  "for ($redirect = 0; $redirect -le 5; $redirect++)",
);
const redirectLoopEnd = releaseAssetsScript.indexOf(
  "throw 'Too many redirects downloading the pinned runtime Release asset.'",
);
assert.ok(
  redirectLoopStart !== -1 && redirectLoopEnd > redirectLoopStart,
  "the redirect-loop anchors must resolve (a vacuous slice would pass on unrelated copies)",
);
// Search from the loop header, not from the file start: a defense-in-depth
// pre-validation call outside the loop (e.g. inside New-RuntimeReleaseHttpClient)
// must not make the in-loop per-hop re-assertion look relocated.
// Comment-stripped (offset-preserving, so the raw anchors stay valid): a `<#
// … #>` block comment around the in-loop re-assertion must not satisfy an
// ordering pin whose message claims every hop is validated.
const perHopAllowlist = releaseAssetsStripped.indexOf(
  "Assert-RuntimeReleaseUri -Uri $Uri",
  redirectLoopStart,
);
const perHopFetch = releaseAssetsStripped.indexOf("$client.GetAsync($Uri", redirectLoopStart);
assert.ok(
  perHopAllowlist > redirectLoopStart &&
    perHopAllowlist < redirectLoopEnd,
  "the endpoint allowlist must be re-asserted inside the redirect loop, so every hop (not just the first URL) is validated",
);
assert.ok(
  perHopAllowlist < perHopFetch &&
    perHopFetch < redirectLoopEnd,
  "each hop's URL must be validated before that hop's request is issued (validating after GetAsync would fetch attacker-controlled redirects first)",
);
// Every shipped .NET generation (Framework, Core, modern) builds the WebProxy
// bypass match string as scheme://host[:port] with no path — neither runtime
// appends the request path, so a bare-authority $ anchor would match today.
// The unanchored (?:/|$) tail is kept as belt-and-braces: it also matches
// should a future runtime ever match the full request URI.
assert.match(
  releaseAssetsScript,
  /\(\?:\/\|\$\)'/u,
  "NO_PROXY bypass patterns must keep the unanchored (?:/|$) tail as belt-and-braces (it also matches if a runtime ever matches the full request URI)",
);
assert.ok(
  releaseAssetsScript.includes("-replace '^[A-Za-z][A-Za-z0-9+.-]+://', ''"),
  "NO_PROXY scheme prefixes must be stripped by a quantified scheme class, or multi-character schemes like https:// are silently ignored",
);
assert.match(
  releaseAssetsScript,
  /NO_PROXY entry '\$entry' was ignored/u,
  "NO_PROXY entries that cannot be parsed must be reported instead of being silently proxied",
);
assert.match(
  releaseAssetsStripped,
  /foreach \(\$entry in \$entries\) \{\s*if \(\[string\]\$entry\.path -cnotmatch '\^payload\/'/u,
  "the pre-download validation loop must iterate the full locked entry set with the payload-identity check as its first body statement (a placeholder collection or a detached validation must flip red; the stripped source keeps a reworded comment from false-reding the adjacency)",
);
// The loop header alone does not pin the validations: require the body
// between the header and the download loop to keep the load-bearing checks.
const validationLoopEnd = releaseAssetsScript.indexOf("$tag = 'runtime-' + $Commit");
assert.ok(
  entryValidationLoop !== -1 && validationLoopEnd > entryValidationLoop,
  "the pre-download validation-loop anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const validationBody = releaseAssetsScript.slice(entryValidationLoop, validationLoopEnd);
assert.match(
  validationBody,
  /\[string\]\$entry\.path -cnotmatch '\^payload\//u,
  "every validated entry must be confined to the payload/ prefix",
);
assert.match(
  validationBody,
  /\[long\]\$entry\.bytes -le 0 -or \[long\]\$entry\.bytes -ge 2GB/u,
  "every validated entry must bound its byte count (non-empty, under the 2GiB cap)",
);
assert.match(
  validationBody,
  /Get-RuntimeReleaseChildPath -Root \$RuntimeRoot -Relative \(\[string\]\$entry\.path\)/u,
  "every validated entry must be resolved through the containment-checked child-path helper",
);
assert.match(
  validationBody,
  /Runtime Release asset names must be unique/u,
  "the validation loop must reject duplicate asset names",
);
assert.match(
  releaseAssetsScript,
  /Hash\.ToLowerInvariant\(\) -cne \[string\]\$Lock\.manifest\.sha256/u,
  "the on-disk manifest hash must be compared with -cne so a mismatch fails closed, not with an inverted equality check",
);
const cacheCopy = releaseAssetsStripped.indexOf("[IO.File]::Copy($cached, $temporary, $false)");
const cacheReVerify = releaseAssetsStripped.indexOf(
  "Test-RuntimeReleaseFile -Path $temporary -Entry $entry)) { throw 'Runtime cache changed while copying.' }",
);
const cachePublish = releaseAssetsStripped.indexOf(
  "Move-RuntimeReleaseFile -Temporary $temporary -Destination $target",
);
assert.ok(
  cacheCopy >= 0 && cacheCopy < cacheReVerify && cacheReVerify < cachePublish,
  "the cached asset must be size+hash re-verified between the copy and its publication into the payload tree (a block-commented re-verify would publish unverified bytes)",
);
assert.ok(
  [...releaseAssetsStripped.matchAll(/-ge 2GB/gu)].length >= 2,
  "both the request guard and the manifest-entry guard must keep the 2GiB per-file cap",
);
assert.match(
  runtimeReleaseBody,
  />= 2L \* 1024 \* 1024 \* 1024\)/u,
  "the C# streaming copy must enforce the same 2GiB cap as the PowerShell guards (the full >= comparison is pinned: a prefix-only pin survives a *2 multiplier or a >= to > flip)",
);
// The comparison pin above survives deleting the expectedBytes <= 0 leg or the
// throw itself. Pin the whole guard through its consequence, so a 0-byte lock
// or an out-of-range expectedBytes cannot enter the streaming copy silently.
assert.match(
  runtimeReleaseBody,
  /if \(expectedBytes <= 0 \|\| expectedBytes >= 2L \* 1024 \* 1024 \* 1024\)\s*throw new ArgumentOutOfRangeException\("expectedBytes"\)/u,
  "the C# streaming copy must reject a non-positive or out-of-range expectedBytes by throwing (both cap legs and the throw consequence are pinned: dropping either leg or downgrading the throw leaves the copy accepting a 0-byte or unbounded lock)",
);
assert.match(
  runtimeReleaseBody,
  /cancellation\.Register\(delegate \{[\s\S]*?input\.Dispose\(\);/u,
  "cancellation must dispose the token-ignoring content stream so a stalled read unblocks instead of hanging past the budget",
);
// Comment-stripped: a block-commented `AllowAutoRedirect = $false` would let
// .NET auto-follow redirect hops into any host while the raw text still
// carries the assignment.
assert.match(
  releaseAssetsStripped,
  /AllowAutoRedirect = \$false/u,
  "redirects must be re-asserted through the endpoint allowlist per hop, not followed blindly",
);
assert.match(
  releaseAssetsScript,
  /Too many redirects downloading the pinned runtime Release asset/u,
  "the redirect loop must be bounded",
);
assert.match(
  releaseAssetsScript,
  /approved GitHub HTTPS endpoint/u,
  "every hop must be rejected unless it is an approved GitHub HTTPS endpoint",
);
const allowlistFnStart = releaseAssetsScript.indexOf("function Assert-RuntimeReleaseUri");
const allowlistFnEnd = releaseAssetsScript.indexOf(
  "throw 'Windows runtime downloads require an approved GitHub HTTPS endpoint.'",
);
assert.ok(
  allowlistFnStart !== -1 && allowlistFnEnd > allowlistFnStart,
  "the Assert-RuntimeReleaseUri body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
// Comment-stripped at raw offsets: `.includes` pins on raw text survive a
// block comment wrapped around the whole guard body.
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
  "the endpoint allowlist must stay exactly the four approved GitHub hosts (a silently added host would be accepted as a redirect target)",
);
// The WebProxy address must carry no credentials: the decoded user/secret flow
// only into NetworkCredential, and the UriBuilder address is scrubbed
// statement-by-statement — dropping the scrub would let user:pass ride the
// proxy address into .NET diagnostics and exception text.
const proxyFnStart = releaseAssetsScript.indexOf("function Get-RuntimeReleaseProxy");
const proxyFnEnd = releaseAssetsScript.indexOf("function New-RuntimeReleaseHttpClient");
assert.ok(
  proxyFnStart !== -1 && proxyFnEnd > proxyFnStart,
  "the Get-RuntimeReleaseProxy body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
// Comment-stripped at raw offsets: the scrub and TryParse pins below claim
// statement anchoring, and a `<# … #>` wrapper around their statements must
// blank the text instead of satisfying the match.
const proxyFn = releaseAssetsStripped.slice(proxyFnStart, proxyFnEnd);
assert.match(
  proxyFn,
  /\$address\.UserName = ''; \$address\.Password = ''/u,
  "the WebProxy address must be scrubbed of decoded credentials (statement-anchored defense-in-depth beside NetworkCredential)",
);
// The userinfo decode must fail with the fixed message: a malformed
// percent-escape throws mid-decode and the raw UriFormatException would echo
// the malformed fragment from the operator's proxy secret.
assert.match(
  proxyFn,
  /^[^\r\n#]*throw 'Windows runtime HTTPS_PROXY userinfo contains an invalid percent-escape\.'/mu,
  "a malformed HTTPS_PROXY userinfo escape must fail with the fixed message instead of the raw decode exception (statement-anchored)",
);
// The NO_PROXY port class is unbounded, so the parse must go through TryParse
// with a 65535 bound and fall to the ignored-entry warning — an unbounded
// [int] cast crashes the whole sync on garbage ports instead.
assert.match(
  proxyFn,
  /^[^\r\n#]*-not \[int\]::TryParse\(\$Matches\['port'\], \[ref\]\$number\) -or \$number -gt 65535/mu,
  "NO_PROXY ports must parse through TryParse with a 65535 bound so garbage ports take the ignored-entry warning, not an overflow crash (statement-anchored)",
);
const clientFnStart = releaseAssetsScript.indexOf("function New-RuntimeReleaseHttpClient");
const clientFnEnd = releaseAssetsScript.indexOf("function Write-RuntimeReleaseDownload");
assert.ok(
  clientFnStart !== -1 && clientFnEnd > clientFnStart,
  "the New-RuntimeReleaseHttpClient body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
// Comment-stripped at raw offsets: the UseProxy bypass pin must fail when the
// statement is block-commented, not match the commented text.
const clientFn = releaseAssetsStripped.slice(clientFnStart, clientFnEnd);
assert.match(
  clientFn,
  /\$client\.Timeout = \[TimeSpan\]::FromMinutes\(10\)/u,
  "the single-attempt no-resume download budget must stay the named 10-minute client timeout",
);
const downloadFnStart = releaseAssetsScript.indexOf("function Write-RuntimeReleaseDownload");
const downloadFnEnd = releaseAssetsScript.indexOf("function Get-RuntimeReleaseChildPath");
assert.ok(
  downloadFnStart !== -1 && downloadFnEnd > downloadFnStart,
  "the Write-RuntimeReleaseDownload body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const downloadFn = releaseAssetsScript.slice(downloadFnStart, downloadFnEnd);
// Comment-stripped at raw offsets: the tunnel-cluster pins below claim
// statement anchoring, and a `<# … #>` wrapper around a guarded statement
// (the in-loop re-assertion, the per-hop bypass consult, the bypass verdicts)
// must blank the text instead of satisfying the match.
const downloadFnStripped = stripPowerShellComments(downloadFn);
assert.match(
  downloadFn,
  /\$previousTls = \[Net\.ServicePointManager\]::SecurityProtocol/u,
  "the TLS 1.2 bump must save the previous SecurityProtocol first",
);
assert.match(
  downloadFn,
  /= \$previousTls -bor \[Net\.SecurityProtocolType\]::Tls12/u,
  "the download window must enable TLS 1.2 for .NET Framework hosts whose OS defaults exclude it",
);
assert.match(
  downloadFn,
  /\[Net\.ServicePointManager\]::SecurityProtocol = \$previousTls/u,
  "the previous SecurityProtocol must be restored in finally after each download window",
);
assert.match(
  releaseAssetsScript,
  /-in @\('', '\.', '\.\.'\)/u,
  "manifest path segments must reject empty, dot, and dot-dot traversal",
);
const childPathStart = releaseAssetsScript.indexOf("function Get-RuntimeReleaseChildPath");
const childPathEnd = releaseAssetsScript.indexOf("function Test-RuntimeReleaseFile");
assert.ok(
  childPathStart !== -1 && childPathEnd > childPathStart,
  "the Get-RuntimeReleaseChildPath body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const childPathBody = releaseAssetsScript.slice(childPathStart, childPathEnd);
// Match against comment-stripped code: a `<# … #>` block comment wrapped
// around either guard would otherwise leave its throw on a whitespace-only
// prefix line and satisfy the statement-anchored pins below.
const childPathCode = stripPowerShellComments(childPathBody);
assert.match(
  childPathCode,
  /\$target\.StartsWith\(\$base \+ \[IO\.Path\]::DirectorySeparatorChar, \[StringComparison\]::OrdinalIgnoreCase\)/u,
  "manifest paths must be containment-checked against the owned root before any write (a message-only pin survives deleting the check)",
);
assert.match(
  childPathCode,
  /while \(\$current\.Length -ge \$base\.Length\) \{\s*if \(Test-Path -LiteralPath \$current\) \{\s*if \(\(\(Get-Item -LiteralPath \$current -Force\)\.Attributes -band \[IO\.FileAttributes\]::ReparsePoint\) -ne 0\)/u,
  "the materialization walk must reject reparse points on every path component, not merely name the rule (a message-only pin survives deleting the walk)",
);
// The structure pins above lose consequence coverage: they are satisfied by a
// neutered comparison (-and $false) or by a throw downgraded to a warning of
// the same string. Pin each guard's if-condition through its throw, forbid a
// short-circuit inside the helper, and re-anchor the throw statements so a
// comment decoy cannot satisfy them.
assert.match(
  childPathCode,
  /if \(-not \$target\.StartsWith\(\$base \+ \[IO\.Path\]::DirectorySeparatorChar, \[StringComparison\]::OrdinalIgnoreCase\)\) \{\s*throw 'Windows runtime payload must remain inside its owned directory\.'/u,
  "the containment check must fail closed through its throw: neutering the comparison or softening the consequence leaves every manifest path writable outside the owned root",
);
assert.match(
  childPathCode,
  /^[^\r\n#]*throw 'Windows runtime payload must remain inside its owned directory\.'/mu,
  "a path escaping the owned root must raise, not warn (statement-anchored: a comment decoy must not satisfy it)",
);
assert.match(
  childPathCode,
  /if \(\(\(Get-Item -LiteralPath \$current -Force\)\.Attributes -band \[IO\.FileAttributes\]::ReparsePoint\) -ne 0\) \{\s*throw 'Windows runtime payload\/cache paths must not contain reparse points\.'/u,
  "the reparse-point walk must fail closed through its throw: downgrading it to a warning leaves the sync following attacker-controlled junctions",
);
assert.match(
  childPathCode,
  /^[^\r\n#]*throw 'Windows runtime payload\/cache paths must not contain reparse points\.'/mu,
  "a reparse point on any walked component must raise, not warn (statement-anchored: a comment decoy must not satisfy it)",
);
assert.doesNotMatch(
  childPathCode,
  /-and \$false|\$false -and|-or \$true|\$true -or/u,
  "the containment and reparse-point guards must not gain a short-circuit that voids their condition",
);
assert.match(
  releaseAssetsScript,
  /Invalid locked runtime asset size/u,
  "0-byte and over-2GiB asset sizes must fail closed",
);
const downloadFnHeadStart = releaseAssetsScript.indexOf("function Write-RuntimeReleaseDownload");
const downloadFnHeadEnd = releaseAssetsScript.indexOf("Add-Type -Path");
assert.ok(
  downloadFnHeadStart !== -1 && downloadFnHeadEnd > downloadFnHeadStart,
  "the download request-guard anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
// Comment-stripped at raw offsets: the request-guard statement pin must fail
// when the guard is block-commented, not match the commented text.
const downloadFnHead = releaseAssetsStripped.slice(downloadFnHeadStart, downloadFnHeadEnd);
assert.match(
  downloadFnHead,
  /if \(\$ExpectedBytes -le 0 -or \$ExpectedBytes -ge 2GB\) \{ throw 'Invalid locked runtime asset size\.' \}/u,
  "the request guard itself must reject 0-byte and >=2GiB expected sizes before any request is issued (an occurrence count cannot attribute which guard mutated)",
);
// Scoped to the download leg (between the request and the cache publication):
// unscoped, this text also matches the materialization leg's re-verify and a
// neutered post-download check would survive on the other site's match.
const downloadLegStart = releaseAssetsScript.indexOf("& $Download $uri $temporary");
const downloadLegEnd = releaseAssetsScript.indexOf(
  "Move-RuntimeReleaseFile -Temporary $temporary -Destination $cached",
);
assert.ok(
  downloadLegStart !== -1 && downloadLegEnd > downloadLegStart,
  "the download-leg anchors must resolve (a renamed cache publication call would otherwise widen this slice to the file tail and let the unscoped materialization leg satisfy the pin)",
);
// Comment-stripped at raw offsets: a block-commented post-download re-verify
// must not satisfy the per-leg pin while unverified bytes enter the cache.
const downloadLeg = releaseAssetsStripped.slice(downloadLegStart, downloadLegEnd);
assert.match(
  downloadLeg,
  /if \(-not \(Test-RuntimeReleaseFile -Path \$temporary -Entry \$entry\)\) \{\s*throw "Pinned runtime Release asset size\/SHA256 mismatch/u,
  "the downloaded artifact must be size+hash-verified inside its own leg before it enters the cache",
);
assert.match(
  releaseAssetsScript,
  /function Move-RuntimeReleaseFile/u,
  "cache and payload publications must go through the atomic replace/move helper",
);
// The binding gate is the transport's identity anchor: it ties every
// download to the locked gitlink and derives the repository the asset URLs
// are built from. Pin its body, not just its presence, so voiding one
// comparison leg (e.g. comparing the lock against a constant instead of the
// requested commit) is caught rather than silently green.
const bindingGateStart = releaseAssetsScript.indexOf("function Assert-RuntimeReleaseLockIdentity");
const bindingGateIf = releaseAssetsScript.indexOf(
  "if ($Commit -cnotmatch '^[a-f0-9]{40}$'",
  bindingGateStart,
);
const bindingGateThrow = releaseAssetsScript.indexOf(
  "throw 'Runtime Release must be bound to the locked GitHub repository and gitlink.'",
  bindingGateIf,
);
const bindingGateClose = releaseAssetsScript.indexOf("\n  }", bindingGateThrow);
const bindingGateCall = releaseAssetsScript.indexOf(
  "$repository = Assert-RuntimeReleaseLockIdentity -Lock $Lock -Commit $Commit",
);
assert.ok(
  bindingGateStart !== -1 &&
    bindingGateIf > bindingGateStart &&
    bindingGateThrow > bindingGateIf &&
    bindingGateClose > bindingGateThrow &&
    bindingGateCall !== -1,
  "the binding-gate anchors must resolve (a vacuous slice would pass on unrelated copies)",
);
// Scope the slice to the if-block itself, through its closing brace. Slicing to
// the line after $repository instead lets the slice absorb whatever gate follows
// the assignment, so the pins below stop being attributable to this gate.
const bindingGate = releaseAssetsStripped.slice(
  bindingGateIf,
  bindingGateClose + 4,
);
assert.match(
  bindingGate,
  /if \(\$Commit -cnotmatch '\^\[a-f0-9\]\{40\}\$' -or \[string\]\$Lock\.source\.commit -cne \$Commit -or\s*\[string\]\$Lock\.source\.url -cnotmatch '\^https:\/\/github\\\.com\/\(\[A-Za-z0-9_\.-\]\+\/\[A-Za-z0-9_\.-\]\+\)\\\.git\$'\) \{\s*throw 'Runtime Release must be bound to the locked GitHub repository and gitlink\.'/u,
  "the binding gate must reach its throw through all three comparison legs: voiding the whole condition with a short-circuit leaves every download unbound from the locked gitlink",
);
assert.doesNotMatch(
  bindingGate,
  /-and \$false|\$false -and|-or \$true|\$true -or/u,
  "the binding gate must not gain a short-circuit that voids its condition",
);
// The repository must derive from this gate's own $Matches capture: the URL leg
// is the last leg evaluated, so moving the assignment below another gate would
// clobber $Matches and derive the download host from the wrong capture. Pin it
// as the gate's immediate successor statement.
const repositoryAssign = releaseAssetsScript.indexOf(
  "$repository = $Matches[1]",
  bindingGateClose,
);
assert.ok(
  repositoryAssign > bindingGateClose + 4,
  "the download repository must derive from the locked URL's captured owner/name, and must land after the gate's closing brace (a slice that starts exactly at the assignment would make the immediate-successor pin below pass vacuously)",
);
assert.match(
  releaseAssetsStripped
    .slice(bindingGateClose + 4, repositoryAssign)
    .split("\n")
    .filter((line) => !line.trimStart().startsWith("#"))
    .join("\n"),
  /^\s*$/u,
  "the repository must be assigned immediately after the binding gate (moving it below the manifest-identity gate would clobber $Matches)",
);
assert.match(
  bindingGate,
  /\$Commit -cnotmatch '\^\[a-f0-9\]\{40\}\$'/u,
  "the requested runtime commit must be a full 40-hex gitlink",
);
assert.match(
  bindingGate,
  /\[string\]\$Lock\.source\.commit -cne \$Commit/u,
  "the locked source commit must be compared against the requested commit itself, not a constant",
);
assert.match(
  bindingGate,
  /\[string\]\$Lock\.source\.url -cnotmatch '\^https:\/\/github\\\.com\/\(\[A-Za-z0-9_.-\]\+\/\[A-Za-z0-9_.-\]\+\)\\\.git\$/u,
  "the locked source URL must be pinned to the locked GitHub repository shape so the download host derives from the lock",
);
assert.match(
  bindingGate,
  /must be bound to the locked GitHub repository and gitlink/u,
  "a violated binding must fail closed with the transport's identity error",
);
// The publication helper's atomicity body is pinned with the same rigor as
// Write-Utf8Atomically: the identical replace-vs-move hazard lives here.
const moveFnStart = releaseAssetsScript.indexOf("function Move-RuntimeReleaseFile");
const moveFnEnd = releaseAssetsScript.indexOf("\nfunction ", moveFnStart);
assert.ok(moveFnStart !== -1 && moveFnEnd > moveFnStart);
const moveBody = releaseAssetsScript.slice(moveFnStart, moveFnEnd);
// Same comment-stripped matching as the atomic writer above.
const moveBodyCode = stripPowerShellComments(moveBody);
assert.match(
  moveBodyCode,
  /^\s*if \(Test-Path -LiteralPath \$Destination\) \{$/mu,
  "the publication helper must branch on an existing destination",
);
assert.match(
  moveBodyCode,
  /^\s*\[IO\.File\]::Replace\(\$Temporary, \$Destination, \[NullString\]::Value\)$/mu,
  "an existing destination must be swapped in via File.Replace (atomic ReplaceFile) with a real null backup (PowerShell coerces a plain $null argument to an empty string, which Replace would resolve as the backup path), because Move-Item -Force deletes the destination before the rename and concurrent staged-runtime readers would observe the file missing",
);
assert.match(
  moveBodyCode,
  /^\s*\[IO\.File\]::Move\(\$Temporary, \$Destination\)$/mu,
  "a fresh destination must still take the plain move path (File.Replace requires an existing destination)",
);
assert.doesNotMatch(
  moveBodyCode,
  /Move-Item/,
  "no delete-before-move primitive may re-enter the publication helper",
);
assert.match(
  runtimeReleaseBody,
  /expectedBytes - total \+ 1/u,
  "the streaming copy must probe one extra byte so an oversized stream cannot pass unnoticed",
);
assert.match(
  runtimeReleaseBody,
  /Runtime Release body exceeds the locked size/u,
  "the streaming copy must abort when the body overshoots the locked byte count",
);
assert.match(
  runtimeReleaseBody,
  /Runtime Release body differs from the locked size/u,
  "the streaming copy must abort on a truncated body (exact-byte lock)",
);

// TLS-to-proxy tunnel transport (r8): .NET Framework's ServicePointManager
// rejects https-scheme proxies outright, so the advertised HTTPS_PROXY=https
// route is carried by the manual CONNECT tunnel in RuntimeReleaseTunnel.cs.
// The branch must be per-hop: each redirect hop re-selects the transport so a
// redirect moving between hosts with different NO_PROXY verdicts cannot ride
// a stale decision.
assert.match(
  downloadFn,
  /if \(\$null -ne \$proxy -and -not \$bypassed -and \[string\]\$proxy\.Address\.Scheme -ceq 'https'\)/u,
  "the tunnel branch must require a proxy, an unbypassed hop, and the exact https scheme together (a bypassed hop must never ride the tunnel)",
);
assert.match(
  downloadFnStripped,
  /\$bypassPatterns = Get-RuntimeReleaseBypassPatterns/u,
  "NO_PROXY must be evaluated once per download, independently of HTTPS_PROXY (a NO_PROXY-only operator still gets direct hops)",
);
assert.match(
  downloadFnStripped,
  /Test-RuntimeReleaseProxyBypass -Patterns \$bypassPatterns -Uri \$Uri/u,
  "every hop must consult the same bypass patterns before tunneling or defaulting",
);
// The bypass CONSULT above is only half the enforcement: the verdict must
// actually keep bypassed hops out of both branch gates. Pin each gate's full
// condition so deleting the `-not $bypassed` leg flips red — dropping it from
// the tunnel gate would CONNECT-tunnel a NO_PROXY-excluded host through the
// excluded proxy, and dropping it from the client gate would hand the hop to
// the configured proxy.
assert.match(
  downloadFnStripped,
  /if \(\$null -ne \$proxy -and -not \$bypassed -and \[string\]\$proxy\.Address\.Scheme -ceq 'https'\)/u,
  "the tunnel branch must stay closed for bypassed hops (dropping -not $bypassed would tunnel NO_PROXY-excluded hosts through the excluded proxy)",
);
assert.match(
  downloadFnStripped,
  /New-RuntimeReleaseHttpClient -Proxy \$\(if \(\$null -ne \$proxy -and -not \$bypassed\) \{ \$proxy \} else \{ \$null \}\)/u,
  "the HttpClient branch must pass a null proxy for bypassed hops (dropping -not $bypassed would hand excluded hops to the configured proxy)",
);
assert.match(
  downloadFnStripped,
  /-Direct:\(\$bypassed\)/u,
  "a bypassed hop passes the explicit direct mode down regardless of whether an override exists",
);
assert.match(
  downloadFnStripped,
  /Connect-RuntimeReleaseTunnel -Proxy \$proxy -Target \$Uri -Cancellation \$deadline\.Token/u,
  "the https-proxy hop must be carried by the CONNECT tunnel",
);
assert.match(
  downloadFnStripped,
  /\$tunnel\.SendRequest\(\$Uri, 'pinvou-windows-runtime\/1', \$deadline\.Token\)/u,
  "the tunneled hop must identify itself with the pinned transport user agent",
);
assert.match(
  downloadFnStripped,
  /\$body = \$tunnel\.BodyStream/u,
  "the tunneled body stream must feed the exact-byte copy",
);
assert.match(
  downloadFnStripped,
  /\$tunnel\.ContentLength/u,
  "the tunneled response must cross-check Content-Length against the locked size like the HttpClient branch",
);
const bypassFnStart = releaseAssetsScript.indexOf(
  "function Test-RuntimeReleaseProxyBypass",
);
const bypassFnEnd = releaseAssetsScript.indexOf(
  "function Connect-RuntimeReleaseTunnel",
  bypassFnStart,
);
assert.ok(
  bypassFnStart !== -1 && bypassFnEnd > bypassFnStart,
  "the Test-RuntimeReleaseProxyBypass body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
// Comment-stripped: a block-comment decoy around the verdict would otherwise
// satisfy both pins while the real authority match is gone.
const bypassFn = stripPowerShellComments(
  releaseAssetsScript.slice(bypassFnStart, bypassFnEnd),
);
assert.match(
  bypassFn,
  /'\{0\}:\/\/\{1\}' -f \$Uri\.Scheme, \$Uri\.Host/u,
  "the manual-tunnel bypass verdict must match the scheme://host authority form the WebProxy bypass list documents",
);
assert.match(
  bypassFn,
  /\$authority -match \$pattern/u,
  "the bypass verdict must evaluate the built NO_PROXY patterns verbatim",
);
const bypassPatternsFnStart = releaseAssetsScript.indexOf(
  "function Get-RuntimeReleaseBypassPatterns",
);
const bypassPatternsFnEnd = releaseAssetsScript.indexOf(
  "function Test-RuntimeReleaseProxyBypass",
  bypassPatternsFnStart,
);
assert.ok(
  bypassPatternsFnStart !== -1 && bypassPatternsFnEnd > bypassPatternsFnStart,
  "the Get-RuntimeReleaseBypassPatterns body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
// Comment-stripped: `return @() # return $bypass` must not satisfy the pin.
const bypassPatternsFn = stripPowerShellComments(
  releaseAssetsScript.slice(bypassPatternsFnStart, bypassPatternsFnEnd),
);
assert.match(
  bypassPatternsFn,
  /\$Environment\['NO_PROXY'\]/u,
  "the pattern builder must read NO_PROXY from the same environment the proxy resolution reads",
);
assert.match(
  bypassPatternsFn,
  /return \$bypass/u,
  "the pattern builder must return the evaluated bypass list for both branches",
);
assert.match(
  releaseAssetsScript,
  /\$proxy\.BypassList = \[string\[\]\]\$bypass/u,
  "the explicit WebProxy must source its bypass list from the same independent pattern builder (one NO_PROXY semantics for both branches)",
);
// Round-9 review P2: the builder emits nothing for an absent/empty/
// all-ignored NO_PROXY — the bare pipeline expression collapses that to
// $null and WebProxy.BypassList rejects null on the shipped Framework
// host, so the assignment must capture a guaranteed non-null empty
// collection (statement-anchored: reverting to the bare cast is RED).
assert.match(
  releaseAssetsScript,
  /\$bypass = @\(Get-RuntimeReleaseBypassPatterns -Environment \$Environment\)\s*\r?\n\s*\$proxy\.BypassList = \[string\[\]\]\$bypass/u,
  "the bypass assignment must capture the builder output as a guaranteed non-null empty collection (statement-anchored: the bare cast is RED on an HTTPS_PROXY-only configuration)",
);
const tunnelConnectorFnStart = releaseAssetsScript.indexOf(
  "function Connect-RuntimeReleaseTunnel",
);
const tunnelConnectorFnEnd = releaseAssetsScript.indexOf(
  "function Get-RuntimeReleaseChildPath",
  tunnelConnectorFnStart,
);
assert.ok(
  tunnelConnectorFnStart !== -1 && tunnelConnectorFnEnd > tunnelConnectorFnStart,
  "the Connect-RuntimeReleaseTunnel body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and pass on unrelated copies)",
);
const tunnelConnectorFn = stripPowerShellComments(
  releaseAssetsScript.slice(tunnelConnectorFnStart, tunnelConnectorFnEnd),
);
// Statement-anchored on the parameter defaults: a bare text pin is satisfied
// by a `# $ProxyCertificateValidation = $null` decoy comment, and the shipped
// defaults are the only thing keeping SslStream chain+name validation in force.
assert.match(
  tunnelConnectorFn,
  /^[ \t]*\$ProxyCertificateValidation = \$null,[ \t]*$/mu,
  "the shipped connector must default the proxy certificate callback to null so SslStream chain+name validation stays in force (statement-anchored: a comment decoy must not satisfy it)",
);
assert.match(
  tunnelConnectorFn,
  /^[ \t]*\$TargetCertificateValidation = \$null[ \t]*$/mu,
  "the shipped connector must default the target certificate callback to null so SslStream chain+name validation stays in force (statement-anchored: a comment decoy must not satisfy it)",
);
assert.doesNotMatch(
  tunnelConnectorFn,
  /\$ProxyCertificateValidation\s*=\s*\{|\$TargetCertificateValidation\s*=\s*\{/u,
  "the shipped connector must not default either certificate callback to a scriptblock (an always-true default would accept any proxy or target certificate and turn the pinned Release download into a TLS MITM target)",
);
const tunnelSource = readApp(
  "src-tauri",
  "packaging",
  "windows",
  "runtime",
  "scripts",
  "RuntimeReleaseTunnel.cs",
);
// Per-leg control: each callback must validate exactly its own hop, so a
// swap (or a shared blanket callback) cannot let a hostile proxy certificate
// pass the target leg or vice versa.
assert.match(
  tunnelSource,
  /new SslStream\(connection\.GetStream\(\), false, proxyValidation\)/u,
  "the proxy TLS leg must validate with the proxy callback only",
);
assert.match(
  tunnelSource,
  /new SslStream\(proxyTls, false, targetValidation\)/u,
  "the target TLS leg must validate with the target callback only, on top of the proxy stream",
);
assert.match(
  tunnelSource,
  /Append\("CONNECT "\)\.Append\(authority\)\.Append\(" HTTP\/1\.1/u,
  "the CONNECT request must use the authority-form request line",
);
assert.match(
  tunnelSource,
  /"Proxy-Authorization: Basic "/u,
  "the CONNECT hop must carry the decoded proxy credentials as Basic (the tunneled request itself stays anonymous)",
);
assert.ok(
  (tunnelSource.match(/SslProtocols\.Tls12/g) || []).length >= 2,
  "both TLS legs (proxy and target) must pin TLS 1.2 explicitly for hosts whose OS defaults exclude it",
);
assert.match(
  tunnelSource,
  /Append\("GET "\)\.Append\(target\.PathAndQuery\)\.Append\(" HTTP\/1\.1/u,
  "the tunneled request must use the origin-form GET target",
);
assert.match(
  tunnelSource,
  /Append\("Connection: close\\r\\n"\)/u,
  "the tunneled GET must close after the locked body so the exact-byte lock stays authoritative",
);
assert.match(
  tunnelSource,
  /code < 200 \|\| code >= 300/u,
  "the CONNECT gate must require a 2xx grant from the proxy",
);
assert.match(
  tunnelSource,
  /HeadLimitBytes = 64 \* 1024/u,
  "the response head must stay bounded against a hostile proxy or endpoint",
);
assert.match(
  packageJson.scripts["test:windows-runtime"],
  /windows_runtime_transport_behavior\.ps1/u,
  "the TLS-to-proxy transport must keep its functional witness in the shipped-host suite",
);

// Round-9 review P2: SendRequest's request/head phase is synchronous and
// sits between Connect's disposal registration and Body.Copy's — a target
// that stalls (or never answers) would park the blocked read past the
// per-hop deadline because the between-bytes token check cannot fire while
// no byte arrives. The phase must carry its own dispose registration.
const sendRequestStart = tunnelSource.indexOf("public int SendRequest");
const sendRequestEnd = tunnelSource.indexOf(
  "private int ParseResponseHead",
  sendRequestStart,
);
assert.ok(
  sendRequestStart !== -1 && sendRequestEnd > sendRequestStart,
  "the SendRequest body anchors must resolve (an unresolved end anchor would silently widen the slice to the file tail and let a decoy placed past the boundary satisfy these pins)",
);
// Comment-stripped: `// cancellation.Register(delegate { guard.Dispose(); })`
// must not satisfy a pin whose own message claims statement anchoring.
const sendRequestFn = stripCSharpComments(
  tunnelSource.slice(sendRequestStart, sendRequestEnd),
);
assert.match(
  sendRequestFn,
  /cancellation\.Register\(delegate/u,
  "the tunneled request/head phase must carry its own dispose-on-cancel registration (statement-anchored: a between-bytes check cannot unblock a parked read)",
);
assert.match(
  sendRequestFn,
  /guard\.Dispose\(\)/u,
  "the SendRequest registration must close the transport so the parked read unblocks",
);
assert.match(
  sendRequestFn,
  /catch \(IOException\)\s*\r?\n\s*\{\s*\r?\n\s*cancellation\.ThrowIfCancellationRequested\(\);/u,
  "a disposed-transport failure must report cancellation when the token fired",
);
// Round-9 review P2: a bypassed hop must be explicitly DIRECT — Proxy=null
// with the handler's default UseProxy=$true hands the hop to the
// process/system default proxy, and the old explicit WebProxy carried its
// own bypass decision that a null proxy does not.
assert.match(
  clientFn,
  /if \(\$Direct\) \{\s*\n\s*\$handler\.UseProxy = \$false/u,
  "an explicit bypass must turn UseProxy off so neither the configured proxy nor the system default sees the hop",
);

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
// The PSModulePath rebuild must derive the system module directory from the
// process system root, never from -WindowsRoot: the parameter (and the win32
// smoke below) may point at a fake Windows tree for the directory repair,
// while module loading still needs the host's real built-in module directory.
assert.match(
  vcRedistTempPreflight,
  /\$systemModulePath = Join-Path \$env:SystemRoot "System32\\WindowsPowerShell\\v1\.0\\Modules"/u,
  "the PSModulePath rebuild must use env:SystemRoot, not the injectable -WindowsRoot parameter",
);
assert.doesNotMatch(
  vcRedistTempPreflight,
  /Join-Path \$WindowsRoot "System32/u,
  "-WindowsRoot must stay scoped to the Temp/Installer repair and never feed the module path rebuild",
);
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
assert.match(
  buildScript,
  /const validatedNsisStaging = usesValidatedNsisStaging\(args\);\s*const windowsRuntime = hasTauriBuildCommand && process\.platform === "win32"\s*\?\s*\(\s*validatedNsisStaging\s*\?\s*describeWindowsRuntime\(\)\s*:\s*stageWindowsRuntime\(\)\s*\)\s*:\s*null;/u,
  "only a build/bundle command must stage the complete packaging runtime (the outer fallback arm must stay null on every other platform and subcommand)",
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

console.log("Windows runtime packaging contract: ok");
