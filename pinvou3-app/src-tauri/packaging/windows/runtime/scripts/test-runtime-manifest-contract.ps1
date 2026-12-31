# Windows runtime manifest contract suite. Scope note: production staging now
# validates via Test-StagedFilesAgainstTrustedManifest / Test-StageManifest
# inside resolve-runtime.ps1 (pinned by tests/windows_runtime_packaging_
# contract.test.js); this suite is the shared library's direct test home for
# the Assert-WindowsRuntimeStagedFilesDeclared/Exact entry points (per-throw-
# site negative cases), run via `npm run test:windows-runtime-manifest` in
# pr-check's Windows job.
#
# The Write-Utf8Atomically assertions below (atomic write / FILE_SHARE_DELETE
# / litter cleanup) dot-source resolve-runtime.ps1 -ImportFunctionsOnly,
# which runs its top-level lock validation (read-only, and it passes against
# the checked-in x86_64.lock.json) before returning ahead of all staging
# work, so no further resolve-runtime.ps1 parity is required for them.
$ErrorActionPreference = "Stop"

. (Join-Path $PSScriptRoot "runtime-manifest-contract.ps1")

function Write-FixtureFile {
  param([string]$Root, [string]$RelativePath, [string]$Content)
  $path = Join-Path $Root $RelativePath.Replace('/', '\')
  New-Item -ItemType Directory -Path (Split-Path -Parent $path) -Force | Out-Null
  [System.IO.File]::WriteAllText($path, $Content, [System.Text.Encoding]::UTF8)
  return $path
}

function New-FixtureEntry {
  param([string]$Root, [string]$RelativePath)
  $path = Join-Path $Root $RelativePath.Replace('/', '\')
  return [pscustomobject]@{
    path = $RelativePath
    bytes = [long](Get-Item -LiteralPath $path).Length
    sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
  }
}

function Assert-Throws {
  param([string]$Name, [string]$MessagePattern = "", [scriptblock]$Action)
  $thrown = $false
  try {
    & $Action
  } catch {
    $thrown = $true
    if (-not [string]::IsNullOrEmpty($MessagePattern) -and $_.Exception.Message -notmatch $MessagePattern) {
      throw "Fixture '$Name' failed for an unexpected reason: $($_.Exception.Message)"
    }
  }
  if (-not $thrown) {
    throw "Expected fixture '$Name' to fail."
  }
}

$fixtureRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("pinvou-runtime-manifest-fixture-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $fixtureRoot | Out-Null
try {
  # runtime-manifest-contract.ps1's Get-WindowsRuntimeRelativePath compares
  # backslash-delimited Windows root prefixes, so the schema1/2 lifecycle cases
  # run on Windows CI (where powershell is 5.1 and the separator is '\'). On
  # non-Windows pwsh runs, skip only that Windows-path block and still execute
  # Write-Utf8Atomically and Test-StageManifest below.
  if ([System.IO.Path]::DirectorySeparatorChar -eq '\') {
  $schema1Root = Join-Path $fixtureRoot "schema1"
  Write-FixtureFile -Root $schema1Root -RelativePath "unmanaged/legacy.txt" -Content "legacy" | Out-Null
  Assert-WindowsRuntimeStagedFilesExact `
    -Manifest ([pscustomobject]@{ schemaVersion = 1 }) `
    -StageRoot $schema1Root

  $schema2Root = Join-Path $fixtureRoot "schema2"
  Write-FixtureFile -Root $schema2Root -RelativePath "payload/archive.zip" -Content "archive" | Out-Null
  Write-FixtureFile -Root $schema2Root -RelativePath "expanded/asr/pinvou-asr.exe" -Content "wrapper" | Out-Null
  $schema2Entries = @(
    New-FixtureEntry -Root $schema2Root -RelativePath "payload/archive.zip"
    New-FixtureEntry -Root $schema2Root -RelativePath "expanded/asr/pinvou-asr.exe"
  )
  $schema2Manifest = [pscustomobject]@{ schemaVersion = 2; stagedFiles = $schema2Entries }
  Assert-WindowsRuntimeStagedFilesExact -Manifest $schema2Manifest -StageRoot $schema2Root

  Assert-Throws -Name "schema2 missing stagedFiles property" -MessagePattern "must contain stagedFiles" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2 }) `
      -StageRoot $schema2Root
  }
  Assert-Throws -Name "schema2 empty stagedFiles" -MessagePattern "must contain stagedFiles" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = @() }) `
      -StageRoot $schema2Root
  }

  # Missing per-entry metadata must be named (entry index + missing fields),
  # not degraded into the generic verification failure or, for a missing
  # path, a canonical-path error with an empty path.
  $entryWithoutPath = [pscustomobject]@{ bytes = 1; sha256 = ("0" * 64) }
  Assert-Throws -Name "schema2 missing path metadata" -MessagePattern "is missing metadata: path" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = @($entryWithoutPath) }) `
      -StageRoot $schema2Root
  }
  $entryWithoutBytes = [pscustomobject]@{ path = "payload/archive.zip"; sha256 = ("0" * 64) }
  Assert-Throws -Name "schema2 missing bytes metadata" -MessagePattern "is missing metadata: bytes" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = @($entryWithoutBytes) }) `
      -StageRoot $schema2Root
  }
  $entryWithoutSha256 = [pscustomobject]@{ path = "payload/archive.zip"; bytes = 1 }
  Assert-Throws -Name "schema2 missing sha256 metadata" -MessagePattern "is missing metadata: sha256" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = @($entryWithoutSha256) }) `
      -StageRoot $schema2Root
  }
  Assert-Throws -Name "schema2 missing lifecycle root" -MessagePattern "lifecycle root is missing" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest $schema2Manifest `
      -StageRoot (Join-Path $fixtureRoot "missing-stage-root")
  }

  Write-FixtureFile -Root $schema2Root -RelativePath "payload/archive.zip" -Content "archive-tampered" | Out-Null
  Assert-Throws -Name "schema2 byte mismatch" -MessagePattern "failed verification \(bytes:" -Action {
    Assert-WindowsRuntimeStagedFilesExact -Manifest $schema2Manifest -StageRoot $schema2Root
  }
  Write-FixtureFile -Root $schema2Root -RelativePath "payload/archive.zip" -Content "Archive" | Out-Null
  Assert-Throws -Name "schema2 sha256 mismatch" -MessagePattern "failed verification \(sha256:" -Action {
    Assert-WindowsRuntimeStagedFilesExact -Manifest $schema2Manifest -StageRoot $schema2Root
  }
  Write-FixtureFile -Root $schema2Root -RelativePath "payload/archive.zip" -Content "archive" | Out-Null
  Assert-WindowsRuntimeStagedFilesExact -Manifest $schema2Manifest -StageRoot $schema2Root

  $missingEntry = [pscustomobject]@{
    path = "expanded/asr/missing.exe"
    bytes = 1
    sha256 = ("0" * 64)
  }
  Assert-Throws -Name "schema2 missing" -MessagePattern "staged file is missing" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = @($schema2Entries + $missingEntry) }) `
      -StageRoot $schema2Root
  }

  $extraPath = Write-FixtureFile -Root $schema2Root -RelativePath "expanded/asr/extra.dll" -Content "extra"
  Assert-Throws -Name "schema2 extra" -MessagePattern "lifecycle contains an extra file" -Action {
    Assert-WindowsRuntimeStagedFilesExact -Manifest $schema2Manifest -StageRoot $schema2Root
  }
  [System.IO.File]::Delete($extraPath)

  $caseDuplicate = [pscustomobject]@{
    path = "Payload/ARCHIVE.zip"
    bytes = [long]$schema2Entries[0].bytes
    sha256 = [string]$schema2Entries[0].sha256
  }
  Assert-Throws -Name "schema2 case duplicate" -MessagePattern "duplicate canonical path" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = @($schema2Entries + $caseDuplicate) }) `
      -StageRoot $schema2Root
  }

  $composed = "expanded/caf$([char]0x00E9).txt"
  $decomposed = "expanded/cafe$([char]0x0301).txt"
  $unicodeDuplicateEntries = @(
    [pscustomobject]@{ path = $composed; bytes = 1; sha256 = ("0" * 64) }
    [pscustomobject]@{ path = $decomposed; bytes = 1; sha256 = ("0" * 64) }
  )
  Assert-Throws -Name "schema2 normalized duplicate" -MessagePattern "duplicate canonical path" -Action {
    Assert-WindowsRuntimeStagedFilesExact `
      -Manifest ([pscustomobject]@{ schemaVersion = 2; stagedFiles = $unicodeDuplicateEntries }) `
      -StageRoot $schema2Root
  }

  # Pattern is per-throw-site (not the shared word "canonical") so a regression
  # in one guard cannot be masked by the other one throwing instead. The
  # whole-path guard's whitespace-only case and the segment guard's
  # trailing-dot / colon (ADS) / trailing-whitespace cases previously shipped
  # without direct assertions -- a guard regression there passed the suite
  # while staging validation weakened.
  foreach ($wholePathViolation in @(
    "/absolute.txt",
    "C:/absolute.txt",
    "payload\archive.zip",
    "   "
  )) {
    Assert-Throws -Name "schema2 non-canonical path $wholePathViolation" -MessagePattern "must be a canonical relative path" -Action {
      Assert-WindowsRuntimeStagedFilesExact `
        -Manifest ([pscustomobject]@{
          schemaVersion = 2
          stagedFiles = @([pscustomobject]@{ path = $wholePathViolation; bytes = 1; sha256 = ("0" * 64) })
        }) `
        -StageRoot $schema2Root
    }
  }

  foreach ($segmentViolation in @(
    "payload//archive.zip",
    "payload/./archive.zip",
    "payload/../archive.zip",
    "payload/archive.zip.",
    "payload /archive.zip",
    "payload/arch:ive.zip"
  )) {
    Assert-Throws -Name "schema2 non-canonical segment $segmentViolation" -MessagePattern "non-canonical segment" -Action {
      Assert-WindowsRuntimeStagedFilesExact `
        -Manifest ([pscustomobject]@{
          schemaVersion = 2
          stagedFiles = @([pscustomobject]@{ path = $segmentViolation; bytes = 1; sha256 = ("0" * 64) })
        }) `
        -StageRoot $schema2Root
    }
  }

  [System.IO.Directory]::Delete((Join-Path $schema2Root "payload"), $true)
  Assert-Throws -Name "schema2 after payload cleanup" -MessagePattern "staged file is missing" -Action {
    Assert-WindowsRuntimeStagedFilesExact -Manifest $schema2Manifest -StageRoot $schema2Root
  }
  }

  # Write-Utf8Atomically keeps shared-visibility descriptors continuously
  # present for the unlocked readers in scripts/tauri/windows-runtime.js:
  # replacement must swap the file in atomically, a failed replacement must
  # preserve the previous generation and leave no temp litter behind.
  . (Join-Path $PSScriptRoot "resolve-runtime.ps1") -ImportFunctionsOnly
  # Production-reader schema-2 requirement, pinned directly. The schema-1
  # pass-through in the Windows block above belongs to the legacy-tolerant
  # Assert-WindowsRuntimeStagedFiles* helpers; production staging and reuse
  # read the trusted manifest only through Read-CompatibleRuntimeManifest,
  # which must demand schemaVersion 2 exactly (and a non-empty stagedFiles
  # set), so a manifest shape the legacy helpers still accept fails closed
  # here.
  $readerManifestRoot = Join-Path $fixtureRoot "reader-schema"
  New-Item -ItemType Directory -Path $readerManifestRoot | Out-Null
  $readerManifestPath = Join-Path $readerManifestRoot "runtime-manifest.json"
  $readerEntries = @([pscustomobject]@{ path = "payload/archive.zip"; bytes = 1; sha256 = ("0" * 64) })
  foreach ($readerCase in @(
    @{ Name = "reader accepts schema2"; SchemaVersion = 2; StagedFiles = $readerEntries; MustFail = $false }
    @{ Name = "reader rejects legacy schema1"; SchemaVersion = 1; StagedFiles = $readerEntries; MustFail = $true }
    @{ Name = "reader rejects schema3"; SchemaVersion = 3; StagedFiles = $readerEntries; MustFail = $true }
    @{ Name = "reader rejects empty stagedFiles"; SchemaVersion = 2; StagedFiles = @(); MustFail = $true }
  )) {
    Write-Utf8WithoutBom -Path $readerManifestPath -Content (
      [pscustomobject]@{
        schemaVersion = $readerCase.SchemaVersion
        target = [string]$lock.target
        stagedFiles = $readerCase.StagedFiles
      } | ConvertTo-Json -Depth 6
    )
    if ($readerCase.MustFail) {
      Assert-Throws -Name $readerCase.Name -MessagePattern "schema or target is incompatible" -Action {
        Read-CompatibleRuntimeManifest -ManifestPath $readerManifestPath
      }
    } elseif ($null -eq (Read-CompatibleRuntimeManifest -ManifestPath $readerManifestPath)) {
      throw "reader fixture '$($readerCase.Name)' must return the parsed manifest."
    }
  }
  $atomicRoot = Join-Path $fixtureRoot "atomic"
  New-Item -ItemType Directory -Path $atomicRoot | Out-Null
  $atomicPath = Join-Path $atomicRoot "descriptor.json"
  Write-Utf8Atomically -Path $atomicPath -Content "first"
  if ([System.IO.File]::ReadAllText($atomicPath) -ne "first") {
    throw "atomic write must create the destination with the requested content"
  }
  foreach ($generation in @("second", "third")) {
    Write-Utf8Atomically -Path $atomicPath -Content $generation
    if ([System.IO.File]::ReadAllText($atomicPath) -ne $generation) {
      throw "atomic replacement must swap in the new content in one operation"
    }
  }
  # A plain .NET reader opens the descriptor without FILE_SHARE_DELETE, which
  # blocks ReplaceFile on Windows: the writer must fail loudly instead of
  # deleting the destination first (Move-Item -Force semantics). POSIX share
  # modes are advisory, so this Windows locking witness runs on Windows CI only.
  if ([System.IO.Path]::DirectorySeparatorChar -eq '\') {
    $sharingReader = [System.IO.File]::Open(
      $atomicPath,
      [System.IO.FileMode]::Open,
      [System.IO.FileAccess]::Read,
      [System.IO.FileShare]::Read
    )
    try {
      Assert-Throws -Name "atomic replace under a sharing reader" -Action {
        Write-Utf8Atomically -Path $atomicPath -Content "interrupted"
      }
    } finally {
      $sharingReader.Dispose()
    }
    if ([System.IO.File]::ReadAllText($atomicPath) -ne "third") {
      throw "a failed atomic replacement must preserve the previous descriptor"
    }
  }
  $tempLitter = @(Get-ChildItem -LiteralPath $atomicRoot -Filter ".descriptor.json.tmp-*" -Force)
  if ($tempLitter.Count -ne 0) {
    throw "atomic replacement left temp files behind: $($tempLitter.Count)"
  }
  Write-Utf8Atomically -Path $atomicPath -Content "fourth"
  if ([System.IO.File]::ReadAllText($atomicPath) -ne "fourth") {
    throw "atomic replacement must succeed again once the reader is gone"
  }

  # Test-StageManifest stage reuse must depend on identity + per-entry
  # path/bytes/sha256 comparison, never on a hand-written manifest byte-size
  # refusal: PS 5.1's ConvertFrom-Json raises MaxJsonLength to Int32.MaxValue,
  # so a manifest larger than the 2 MB standalone JavaScriptSerializer default
  # both serializes and deserializes cleanly and must be reusable (a size-based
  # refusal rebuilt the entire multi-GB runtime on every run).
  $largeStageRoot = Join-Path $fixtureRoot "large-stage"
  New-Item -ItemType Directory -Path $largeStageRoot | Out-Null
  $largeEntries = @(1..9000 | ForEach-Object {
    [pscustomobject]@{
      path = ("runtime/node/node_modules/pkg-{0}/lib/" -f $_) + ("x" * 140) + "/index.js"
      bytes = 12345
      sha256 = ("0123456789abcdef" * 4)
    }
  })
  $largeManifestContent = Get-StageManifestContent -Root $largeStageRoot -KnownFiles $largeEntries
  $largeManifestPath = Join-Path $largeStageRoot ".stage-manifest.json"
  Write-Utf8WithoutBom -Path $largeManifestPath -Content $largeManifestContent
  $largeManifestBytes = [long]([System.IO.FileInfo]::new($largeManifestPath)).Length
  if ($largeManifestBytes -le 2MB) {
    throw "fixture sanity: the >2 MB stage manifest must exceed 2 MB on disk, got $largeManifestBytes bytes"
  }
  if (-not (Test-StageManifest -ManifestPath $largeManifestPath -TrustedEntries $largeEntries)) {
    throw "a valid >2 MB .stage-manifest.json ($largeManifestBytes bytes) must pass Test-StageManifest and be reused, not trigger a perpetual restage"
  }

  # Non-vacuity: with size refusal gone, tampered content and missing entries
  # must still decline reuse.
  $tamperedEntries = @(
    [pscustomobject]@{ path = $largeEntries[0].path; bytes = 54321; sha256 = $largeEntries[0].sha256 }
  ) + $largeEntries[1..($largeEntries.Count - 1)]
  if (Test-StageManifest -ManifestPath $largeManifestPath -TrustedEntries $tamperedEntries) {
    throw "Test-StageManifest must still decline reuse when a trusted file size differs"
  }
  $subsetEntries = $largeEntries[0..($largeEntries.Count - 2)]
  if (Test-StageManifest -ManifestPath $largeManifestPath -TrustedEntries $subsetEntries) {
    throw "Test-StageManifest must still decline reuse when a trusted entry is missing"
  }
} finally {
  Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "Windows runtime manifest lifecycle fixture: ok"
