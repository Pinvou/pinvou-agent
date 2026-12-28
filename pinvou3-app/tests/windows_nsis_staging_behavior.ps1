$ErrorActionPreference = "Stop"

# Functional witness for long-path-aware repeat staging cleanup on the shipped
# host: the node contract suite pins the source, and this suite runs the real
# Clear-StagingTree against fixtures the old Remove-Item cleanup provably
# cannot remove (deep past MAX_PATH, read-only, hidden, junctioned), twice in
# a row, on the same Windows PowerShell the shipped pipeline entry points
# spawn. Two consecutive collections must both succeed -- the pre-fix failure
# mode left the root behind and made the next collection abort at the
# fail-closed root-exists check.

$appRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$stagingScriptPath = Join-Path $appRoot "src-tauri\packaging\windows\nsis\scripts\stage-resources.ps1"
. $stagingScriptPath -ImportFunctionsOnly

function Assert-True {
  param([bool]$Condition, [string]$Message)
  if (-not $Condition) {
    throw $Message
  }
}

$fixtureRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("pinvou-nsis-staging-behavior-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $fixtureRoot -Force | Out-Null

# The junction control points outside the tree: cleanup must delete the link
# itself and never descend into its target.
$canaryRoot = Join-Path $fixtureRoot "canary-target"
New-Item -ItemType Directory -Path $canaryRoot -Force | Out-Null
$canaryPath = Join-Path $canaryRoot "canary.txt"
[System.IO.File]::WriteAllText($canaryPath, "must survive cleanup")

function New-DeepStageFixture {
  param([string]$Root)
  # Grow segment-wise until the full path clears 300 characters: plain
  # Remove-Item -Recurse fails past MAX_PATH (260) wherever the host's temp
  # directory sits, and the deterministic >300 target keeps the witness valid
  # on every runner.
  $current = $Root
  $segment = "collection-segment-" + ("d" * 24)
  # The deep CREATION itself goes through the \?\ extended namespace:
  # a plain New-Item/WriteAllText past MAX_PATH
  # depends on the host's long-path opt-in and dies with
  # DirectoryNotFoundException on stock Win10 hosts, before cleanup runs.
  while ($current.Length -le 300) {
    $current = Join-Path $current $segment
    $null = [System.IO.Directory]::CreateDirectory((Get-StageExtendedPath $current))
  }
  # A deep leaf with a long name, made read-only like shipped payload files
  # can be, plus a hidden marker at the root.
  $longName = "leaf-" + ("f" * 100) + ".bin"
  $leafPath = Join-Path $current $longName
  [System.IO.File]::WriteAllText((Get-StageExtendedPath $leafPath), "deep leaf payload")
  $leaf = [System.IO.FileInfo]::new((Get-StageExtendedPath $leafPath))
  $leaf.IsReadOnly = $true
  $hiddenPath = Join-Path $Root ".hidden-marker"
  [System.IO.File]::WriteAllText($hiddenPath, "hidden")
  $hidden = [System.IO.FileInfo]::new($hiddenPath)
  $hidden.Attributes = $hidden.Attributes -bor [System.IO.FileAttributes]::Hidden
  # A junction pointing outside the tree: cleanup must remove the link only.
  $junctionPath = Join-Path $Root "linked-resources"
  $null = New-Item -ItemType Junction -Path $junctionPath -Target $canaryRoot
  return @{ RootPath = $Root; LeafPath = $leafPath; JunctionPath = $junctionPath }
}

try {
  # Collection one.
  $stageOne = New-DeepStageFixture -Root (Join-Path $fixtureRoot "nsis-stage-1")
  Assert-True ($stageOne.LeafPath.Length -gt 300) "the deep fixture must clear MAX_PATH before cleanup runs"
  Clear-StagingTree -Path $stageOne.RootPath
  Assert-True (-not (Test-Path -LiteralPath $stageOne.RootPath)) "the first collection's deep staging tree must be removed (plain Remove-Item leaves it behind past MAX_PATH)"
  Assert-True (Test-Path -LiteralPath $canaryPath) "cleanup must never follow a junction into its target"
  Assert-True (-not (Test-Path -LiteralPath $stageOne.JunctionPath)) "the junction link itself must be removed with the tree"

  # Collection two, then a repeat collection at the same path: the shipped
  # shape is stage -> clear -> stage again into the same root.
  $stageTwo = New-DeepStageFixture -Root (Join-Path $fixtureRoot "nsis-stage-2")
  Clear-StagingTree -Path $stageTwo.RootPath
  Assert-True (-not (Test-Path -LiteralPath $stageTwo.RootPath)) "the second collection's deep staging tree must be removed"

  $stageThree = New-DeepStageFixture -Root $stageTwo.RootPath
  # The >MAX_PATH leaf must be probed through the extended namespace too:
  # a plain Test-Path is MAX_PATH-bound and reports the just-created leaf
  # as missing on hosts without the long-path opt-in (the same host
  # dependence the fixture creation had).
  Assert-True ([System.IO.File]::Exists((Get-StageExtendedPath $stageThree.LeafPath))) "the repeat collection must rebuild into the cleared root"
  Clear-StagingTree -Path $stageThree.RootPath
  Assert-True (-not (Test-Path -LiteralPath $stageThree.RootPath)) "the repeat collection at the same path must clear again"

  # An absent path is a no-op, matching the old SilentlyContinue semantics.
  Clear-StagingTree -Path $stageThree.RootPath

  # Child symbolic-link directory nested below a regular directory must be
  # unlinked like any junction, never walked into.
  $childLinkTree = Join-Path $fixtureRoot "child-symlink-tree"
  $childSubDir = Join-Path $childLinkTree "nested/sub"
  New-Item -ItemType Directory -Path $childSubDir -Force | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $childLinkTree "local.txt"), "staged")
  $childSymlink = Join-Path $childSubDir "child-link"
  $childLinkItemType = if ([System.IO.Path]::DirectorySeparatorChar -eq '\') { 'Junction' } else { 'SymbolicLink' }
  New-Item -ItemType $childLinkItemType -Path $childSymlink -Target $canaryRoot -ErrorAction Stop | Out-Null
  Clear-StagingTree -Path $childLinkTree
  Assert-True (-not (Test-Path -LiteralPath $childLinkTree)) "tree with a nested child symlink directory must be removed"
  Assert-True (Test-Path -LiteralPath $canaryPath) "child symlink directory must never be descended into during cleanup"
  Assert-True ((Get-Content -LiteralPath $canaryPath -Raw) -eq "must survive cleanup") "canary target contents must stay intact"

  # A staging ROOT that is itself a junction or symlink (a common cache
  # redirection layout) must be unlinked without enumerating its target.
  $rootTarget = Join-Path $fixtureRoot "root-link-target"
  New-Item -ItemType Directory -Path (Join-Path $rootTarget "deep/sub") -Force | Out-Null
  [System.IO.File]::WriteAllText((Join-Path $rootTarget "root-canary.txt"), "outside root canary")
  [System.IO.File]::WriteAllText((Join-Path $rootTarget "deep/sub/deep-canary.txt"), "outside nested canary")
  $rootCanaries = @(
    (Join-Path $rootTarget "root-canary.txt"),
    (Join-Path $rootTarget "deep/sub/deep-canary.txt")
  )

  $onWindowsHost = [System.IO.Path]::DirectorySeparatorChar -eq '\'
  foreach ($linkKind in @("Junction", "SymbolicLink")) {
    $rootLink = Join-Path $fixtureRoot ("root-link-" + $linkKind)
    if ($linkKind -eq "SymbolicLink" -and $onWindowsHost) {
      # Directory symlink creation on Windows needs Developer Mode/elevation;
      # junction coverage above already exercises Windows root reparse points.
      try {
        New-Item -ItemType SymbolicLink -Path $rootLink -Target $rootTarget -ErrorAction Stop | Out-Null
      } catch {
        continue
      }
    } else {
      New-Item -ItemType $linkKind -Path $rootLink -Target $rootTarget -ErrorAction Stop | Out-Null
    }
    $fixtureAttrs = [System.IO.DirectoryInfo]::new($rootLink).Attributes
    Assert-True (($fixtureAttrs -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) "root $linkKind fixture must be a reparse point"
    Clear-StagingTree -Path $rootLink
    Assert-True (-not (Test-Path -LiteralPath $rootLink)) "root $linkKind must be unlinked by Clear-StagingTree"
    foreach ($canary in $rootCanaries) {
      Assert-True (Test-Path -LiteralPath $canary) "root $linkKind target files must survive link cleanup: $canary"
    }
  }

  # A broken root link (target already gone) is still a reparse point and must
  # not survive to confuse the caller's fail-closed root check or New-Item.
  if (-not $onWindowsHost) {
    $brokenRoot = Join-Path $fixtureRoot "broken-root-link"
    New-Item -ItemType SymbolicLink -Path $brokenRoot -Target (Join-Path $fixtureRoot "does-not-exist-target") -ErrorAction Stop | Out-Null
    Clear-StagingTree -Path $brokenRoot
    $brokenLeftover = $false
    try {
      $leftoverAttrs = [System.IO.DirectoryInfo]::new($brokenRoot).Attributes
      $brokenLeftover = ([int]$leftoverAttrs -ne -1)
    } catch { $brokenLeftover = $false }
    Assert-True (-not $brokenLeftover) "a broken root reparse-point link must be unlinked even though Test-Path follows targets"
  }

  # Robocopy exit-code boundary: 0-7 succeed (and do not leak $LASTEXITCODE),
  # negative crash codes and >=8 fail, output capture survives, and a stale
  # caller $LASTEXITCODE cannot leak into a fresh invocation.
  $script:robocopyShimCode = 0
  $script:robocopyShimSetCode = $true
  $script:robocopyShimArgs = @()
  function robocopy.exe {
    $script:robocopyShimArgs = @($args)
    foreach ($n in 1..8) { "robocopy-line-$n" }
    if ($script:robocopyShimSetCode) {
      $global:LASTEXITCODE = $script:robocopyShimCode
    }
  }
  $copySource = Join-Path $fixtureRoot "copy-source"
  $copyDest = Join-Path $fixtureRoot "copy-dest"
  New-Item -ItemType Directory -Path $copySource -Force | Out-Null
  try {
    foreach ($okCode in @(0, 1, 3, 7)) {
      $script:robocopyShimSetCode = $true
      $script:robocopyShimCode = $okCode
      $global:LASTEXITCODE = 9
      Copy-DirectoryContents -Source ($copySource + '\') -Destination ($copyDest + '\')
      Assert-True ($LASTEXITCODE -eq 0) "robocopy success code $okCode must not leak as a non-zero LASTEXITCODE"
      Assert-True ($script:robocopyShimArgs -contains '/XJ') "robocopy invocation must keep /XJ so junctions are not copied/descended"
      Assert-True (-not ($script:robocopyShimArgs[0].EndsWith('\') -or $script:robocopyShimArgs[0].EndsWith('/'))) "robocopy source trailing separator must be stripped"
      Assert-True (-not ($script:robocopyShimArgs[1].EndsWith('\') -or $script:robocopyShimArgs[1].EndsWith('/'))) "robocopy destination trailing separator must be stripped"
    }

    # Stale exit code from an earlier native command with a shim/wrapper that
    # never assigns LASTEXITCODE: pre-call reset must make this succeed.
    $script:robocopyShimSetCode = $false
    $global:LASTEXITCODE = 8
    Copy-DirectoryContents -Source $copySource -Destination $copyDest
    Assert-True ($LASTEXITCODE -eq 0) "stale prior LASTEXITCODE must be reset before invoking robocopy"

    foreach ($failCode in @(-1073741510, -1, 8, 16)) {
      $script:robocopyShimSetCode = $true
      $script:robocopyShimCode = $failCode
      $global:LASTEXITCODE = 0
      $thrownMessage = $null
      try {
        Copy-DirectoryContents -Source $copySource -Destination $copyDest
      } catch {
        $thrownMessage = $_.Exception.Message
      }
      Assert-True ($null -ne $thrownMessage) "robocopy exit code $failCode must fail staging"
      Assert-True ($thrownMessage -match [regex]::Escape("robocopy exit code $failCode")) "failure must report actual robocopy exit code $failCode, got: $thrownMessage"
      Assert-True ($thrownMessage.Contains('robocopy-line-8') -and $thrownMessage.Contains('robocopy-line-4') -and -not $thrownMessage.Contains('robocopy-line-3')) "failure must include the last 5 output lines as its tail"
    }
  } finally {
    Remove-Item -LiteralPath Function:\robocopy.exe -Force -ErrorAction SilentlyContinue
    $global:LASTEXITCODE = 0
  }

  # End-to-end -ValidateOnly parse of a >2 MB NSIS manifest.json on the running
  # PowerShell edition (PS 5.1 on Windows CI, pwsh locally). Proves the real
  # ConvertFrom-Json path handles large staged inventories on every edition
  # and that the catch blocks are only named failure guards, not size gates.
  $sandboxTauri = Join-Path $fixtureRoot "sandbox\src-tauri"
  $sandboxScriptDir = Join-Path $sandboxTauri "packaging\windows\nsis\scripts"
  New-Item -ItemType Directory -Path $sandboxScriptDir -Force | Out-Null
  $sandboxScript = Join-Path $sandboxScriptDir "stage-resources.ps1"
  Copy-Item -LiteralPath $stagingScriptPath -Destination $sandboxScript -Force
  Copy-Item -LiteralPath (Join-Path $appRoot "src-tauri\packaging\windows\nsis\installer-hooks.nsh") -Destination (Join-Path $sandboxTauri "packaging\windows\nsis\installer-hooks.nsh") -Force

  $sandboxRelease = Join-Path $sandboxTauri "target\release"
  $sandboxStage = Join-Path $sandboxRelease "nsis-stage"
  $sandboxResources = Join-Path $sandboxStage "resources"
  $sandboxVcRedistDir = Join-Path $sandboxTauri "target\windows-runtime\nsis\vc_redist"
  [void][System.IO.Directory]::CreateDirectory((Get-StageExtendedPath $sandboxResources))
  [void][System.IO.Directory]::CreateDirectory((Get-StageExtendedPath $sandboxVcRedistDir))
  [System.IO.File]::WriteAllText((Get-StageExtendedPath (Join-Path $sandboxRelease "pinvou3-tauri.exe")), "stub")
  [System.IO.File]::WriteAllText((Get-StageExtendedPath (Join-Path $sandboxVcRedistDir "VC_redist.x64.exe")), "stub")

  $mappingSource = "target/windows-runtime/stage/expanded/node/"
  $sandboxRelFiles = [System.Collections.Generic.List[string]]::new()
  for ($d = 0; $d -lt 28; $d++) {
    $dirName = "d" + $d.ToString("00") + "-" + ("s" * 170)
    # The 174-char leaf directory sits past MAX_PATH once rooted under the
    # Windows CI temp sandbox: plain New-Item throws PathTooLongException on
    # Windows PowerShell 5.1 before -ValidateOnly can run, so create through
    # the extended namespace like the deep cleanup fixture above.
    $sandboxDirFull = Join-Path (Join-Path $sandboxResources "res") $dirName
    [void][System.IO.Directory]::CreateDirectory((Get-StageExtendedPath $sandboxDirFull))
    for ($f = 0; $f -lt 100; $f++) {
      $index = $d * 100 + $f
      $rel = "res/$dirName/file-$index-" + ("n" * 225) + ".txt"
      $fullLeaf = Join-Path $sandboxResources $rel
      [System.IO.File]::WriteAllText((Get-StageExtendedPath $fullLeaf), "x")
      $sandboxRelFiles.Add($rel)
    }
  }
  $sandboxStagingFiles = @($sandboxRelFiles)
  $sandboxManifest = [ordered]@{
    schemaVersion = 3
    generatedAtUtc = [DateTime]::UtcNow.ToString("o")
    appVersion = "0.0.0-test"
    mainBinary = "target/release/pinvou3-tauri.exe"
    installerHooks = "target/release/nsis-stage/installer-hooks.nsh"
    resourceFileCount = $sandboxStagingFiles.Count
    resourceBytes = [long]$sandboxStagingFiles.Count
    mappings = @([ordered]@{ source = $mappingSource; files = $sandboxStagingFiles })
    files = $sandboxStagingFiles
  }
  Write-Utf8WithoutBom -Path (Join-Path $sandboxStage "manifest.json") -Content ($sandboxManifest | ConvertTo-Json -Depth 8)
  $sandboxManifestBytes = [long]([System.IO.FileInfo]::new((Join-Path $sandboxStage "manifest.json"))).Length
  Assert-True ($sandboxManifestBytes -gt 2MB) "sandbox NSIS manifest.json fixture must exceed 2 MB, got $sandboxManifestBytes bytes"

  $sandboxConfig = [ordered]@{
    bundle = [ordered]@{
      resources = [ordered]@{ $mappingSource = $null }
      windows = [ordered]@{ nsis = [ordered]@{ installerHooks = "target/release/nsis-stage/installer-hooks.nsh" } }
    }
  }
  Write-Utf8WithoutBom -Path (Join-Path $sandboxStage "tauri.nsis-stage.conf.json") -Content ($sandboxConfig | ConvertTo-Json -Depth 8)

  $hostExe = (Get-Process -Id $PID).Path
  $sandboxHooksPath = Join-Path $sandboxStage "installer-hooks.nsh"
  & $hostExe -NoProfile -ExecutionPolicy Bypass -Command ". '$sandboxScript' -ImportFunctionsOnly; Write-Utf8WithoutBom -Path '$sandboxHooksPath' -Content (New-StagingInstallerHooksContent -StagedResourceBytes (Get-StagedResourceBytes))" | Out-Null
  Assert-True ($LASTEXITCODE -eq 0) "sandbox expected installer hooks generation failed (exit $LASTEXITCODE)"

  $validateOutput = & $hostExe -NoProfile -ExecutionPolicy Bypass -File $sandboxScript -ValidateOnly
  Assert-True ($LASTEXITCODE -eq 0) "stage-resources.ps1 -ValidateOnly must succeed on a >2 MB manifest.json ($sandboxManifestBytes bytes) under this PowerShell edition (exit $LASTEXITCODE): $validateOutput"
  Assert-True ("$validateOutput" -match "Validated NSIS staging: 2800 resource files") "sandbox validation must report all 2800 staged files, got: $validateOutput"

  # File-symlink source inventory alignment with robocopy /XJ: file reparse
  # points must be excluded from both Get-SourceTreeEntries and the mapped
  # relative manifest inventory, just like directory links already are.
  $symlinkSource = Join-Path $fixtureRoot "source-with-file-symlink"
  $symlinkTargetOutside = Join-Path $fixtureRoot "symlink-outside-dir"
  [void][System.IO.Directory]::CreateDirectory((Join-Path $symlinkSource "sub"))
  [void][System.IO.Directory]::CreateDirectory($symlinkTargetOutside)
  [System.IO.File]::WriteAllText((Join-Path $symlinkSource "real.txt"), "real")
  [System.IO.File]::WriteAllText((Join-Path $symlinkSource "sub/also.txt"), "also")
  [System.IO.File]::WriteAllText((Join-Path $symlinkTargetOutside "outside.txt"), "outside-canary")
  $fileSymlinkPath = Join-Path $symlinkSource "linked-file.txt"
  $danglingFileSymlink = Join-Path $symlinkSource "dangling-file.txt"
  $dirSymlinkInSource = Join-Path $symlinkSource "linked-dir"
  try {
    New-Item -ItemType SymbolicLink -Path $fileSymlinkPath -Target (Join-Path $symlinkTargetOutside "outside.txt") -ErrorAction Stop | Out-Null
  } catch {
    if ($onWindowsHost) {
      Write-Warning "file symlink creation privilege unavailable; skipping file-symlink inventory leg"
    } else {
      throw
    }
  }
  if (Test-Path -LiteralPath $fileSymlinkPath) {
    try {
      if ($onWindowsHost) {
        New-Item -ItemType Junction -Path $dirSymlinkInSource -Target $symlinkTargetOutside -ErrorAction Stop | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $dirSymlinkInSource -Target $symlinkTargetOutside -ErrorAction Stop | Out-Null
      }
    } catch { }
    if (-not $onWindowsHost) {
      try {
        New-Item -ItemType SymbolicLink -Path $danglingFileSymlink -Target (Join-Path $fixtureRoot "no-such-target.txt") -ErrorAction Stop | Out-Null
      } catch { }
    }

    $sourceEntries = @(Get-SourceTreeEntries -Root $symlinkSource)
    Assert-True ($sourceEntries.Count -eq 2) "Get-SourceTreeEntries must list only the 2 regular files, skipping file symlinks and dir links, got: $($sourceEntries -join ',')"
    Assert-True (-not ($sourceEntries -contains $fileSymlinkPath)) "Get-SourceTreeEntries must not include the file symlink"
    $mappedSymlinkFiles = @(Get-NsisMappedSourceFiles -SourcePath $symlinkSource -DestinationSpec "runtime/test/")
    Assert-True ($mappedSymlinkFiles.Count -eq 2 -and $mappedSymlinkFiles -contains "runtime/test/real.txt" -and $mappedSymlinkFiles -contains "runtime/test/sub/also.txt") "mapped source inventory must match robocopy /XJ copy set, got: $($mappedSymlinkFiles -join ',')"
    Assert-True (Test-Path -LiteralPath (Join-Path $symlinkTargetOutside "outside.txt")) "outside symlink target canary must stay intact"

    # Clean up links without descending before fixture teardown.
    [System.IO.File]::Delete($fileSymlinkPath)
    try { [System.IO.Directory]::Delete($dirSymlinkInSource, $false) } catch { }
    if (-not $onWindowsHost) {
      try { [System.IO.File]::Delete($danglingFileSymlink) } catch { }
    }
  }

  # Pre-existing regular file at a staging root (P3 non-container root).
  $clearFileRoot = Join-Path $fixtureRoot "staging-root-file"
  [System.IO.File]::WriteAllText($clearFileRoot, "stale file at root")
  $clearFileItem = [System.IO.FileInfo]::new($clearFileRoot)
  $clearFileItem.IsReadOnly = $true
  Clear-StagingTree -Path $clearFileRoot
  Assert-True (-not [System.IO.File]::Exists((Get-StageExtendedPath $clearFileRoot))) "Clear-StagingTree must remove a read-only regular file pre-existing at the staging root"
  Clear-StagingTree -Path $clearFileRoot

  # Ordinal hooks/manifest sort leg: culture Sort-Object (NLS and ICU alike)
  # weighs '-' differently from ordinal UTF-16 code units, and word sort ties on
  # case/punctuation. Hook Delete lines, depth-then-name RMDir lines, mapping
  # inventories, and -ValidateOnly must all follow StringComparer.Ordinal.
  $emptySorted = @(Sort-NsisOrdinalStrings -Values @())
  $singleSorted = @(Sort-NsisOrdinalStrings -Values @("only"))
  Assert-True ($emptySorted.Count -eq 0 -and $singleSorted.Count -eq 1 -and $singleSorted[0] -eq "only") "ordinal string sort must handle empty and single-element inputs"
  $caseAndPunctSorted = @(Sort-NsisOrdinalStrings -Values @("a1", "A1", "_a", "-a", "coop", "co-op"))
  Assert-True (($caseAndPunctSorted -join "`n") -ceq (@("-a", "A1", "_a", "a1", "co-op", "coop") -join "`n")) "ordinal string sort must break case/punctuation ties by code unit without culture folding, got: $($caseAndPunctSorted -join ', ')"

  $ordTauri = Join-Path $fixtureRoot "ordinal\sandbox\src-tauri"
  $ordScriptDir = Join-Path $ordTauri "packaging\windows\nsis\scripts"
  New-Item -ItemType Directory -Path $ordScriptDir -Force | Out-Null
  $ordScript = Join-Path $ordScriptDir "stage-resources.ps1"
  Copy-Item -LiteralPath $stagingScriptPath -Destination $ordScript -Force
  Copy-Item -LiteralPath (Join-Path $appRoot "src-tauri\packaging\windows\nsis\installer-hooks.nsh") -Destination (Join-Path $ordTauri "packaging\windows\nsis\installer-hooks.nsh") -Force

  $ordRelease = Join-Path $ordTauri "target\release"
  $ordStage = Join-Path $ordRelease "nsis-stage"
  $ordResources = Join-Path $ordStage "resources"
  $ordVcRedistDir = Join-Path $ordTauri "target\windows-runtime\nsis\vc_redist"
  $ordMappingSource = "target/windows-runtime/stage/expanded/node/"
  $ordSourceDir = Join-Path $ordTauri "target\windows-runtime\stage\expanded\node"
  [void][System.IO.Directory]::CreateDirectory((Join-Path $ordResources "runtime"))
  [void][System.IO.Directory]::CreateDirectory($ordVcRedistDir)
  [void][System.IO.Directory]::CreateDirectory($ordSourceDir)
  [System.IO.File]::WriteAllText((Join-Path $ordRelease "pinvou3-tauri.exe"), "stub")
  [System.IO.File]::WriteAllText((Join-Path $ordVcRedistDir "VC_redist.x64.exe"), "stub")

  $ordRelativePaths = @(
    "runtime/A1/x.js",
    "runtime/co-op/deep/a-b.txt",
    "runtime/coop/deep/ab.txt",
    "runtime/node/co-op",
    "runtime/node/coop",
    "runtime/node/index-browser.js",
    "runtime/node/index.js",
    "runtime/node/npm-cli.js",
    "runtime/node/npm.cmd",
    "runtime/node/npm.ps1"
  )
  foreach ($rel in $ordRelativePaths) {
    $stagedLeaf = Join-Path $ordResources ($rel.Replace('/', '\'))
    [void][System.IO.Directory]::CreateDirectory((Split-Path -Parent $stagedLeaf))
    [System.IO.File]::WriteAllText($stagedLeaf, "x")
  }
  foreach ($leaf in @("co-op", "coop", "index-browser.js", "index.js", "npm-cli.js", "npm.cmd", "npm.ps1")) {
    [System.IO.File]::WriteAllText((Join-Path $ordSourceDir $leaf), "x")
  }
  [void][System.IO.Directory]::CreateDirectory((Join-Path $ordResources "runtime\empty-dir"))

  $stagingResourcesRoot = $ordResources
  $baseInstallerHooksPath = Join-Path $ordTauri "packaging\windows\nsis\installer-hooks.nsh"
  $ordMappingFiles = @(Get-NsisMappedSourceFiles -SourcePath $ordSourceDir -DestinationSpec "runtime/node")
  $expectedMappedFiles = @(
    "runtime/node/co-op",
    "runtime/node/coop",
    "runtime/node/index-browser.js",
    "runtime/node/index.js",
    "runtime/node/npm-cli.js",
    "runtime/node/npm.cmd",
    "runtime/node/npm.ps1"
  )
  Assert-True (($ordMappingFiles -join "`n") -ceq ($expectedMappedFiles -join "`n")) "Get-NsisMappedSourceFiles must sort mapped paths ordinally, got: $($ordMappingFiles -join ', ')"

  $ordStagedFiles = @(Get-NsisStagedRelativeFiles)
  Assert-True (($ordStagedFiles -join "`n") -ceq ($ordRelativePaths -join "`n")) "Get-NsisStagedRelativeFiles must sort staged paths ordinally (npm-cli.js before npm.cmd, co-op before coop), got: $($ordStagedFiles -join ', ')"

  $expectedOrdDirs = @(
    "runtime/co-op/deep",
    "runtime/coop/deep",
    "runtime/A1",
    "runtime/co-op",
    "runtime/coop",
    "runtime/empty-dir",
    "runtime/node",
    "runtime"
  )
  $ordDirs = @(Get-StagedRelativeDirectories)
  Assert-True (($ordDirs -join "`n") -ceq ($expectedOrdDirs -join "`n")) "Get-StagedRelativeDirectories must sort depth-descending then ordinal, got: $($ordDirs -join ', ')"

  $ordManifest = [ordered]@{
    schemaVersion = 3
    generatedAtUtc = [DateTime]::UtcNow.ToString("o")
    appVersion = "0.0.0-test"
    mainBinary = "target/release/pinvou3-tauri.exe"
    installerHooks = "target/release/nsis-stage/installer-hooks.nsh"
    resourceFileCount = $ordStagedFiles.Count
    resourceBytes = [long](Get-StagedResourceBytes)
    mappings = @()
    files = $ordStagedFiles
  }
  $ordRestFiles = @($ordStagedFiles | Where-Object { $expectedMappedFiles -cnotcontains $_ })
  $ordManifest.mappings = @(
    [ordered]@{ source = $ordMappingSource; files = $ordMappingFiles },
    [ordered]@{ source = "assets/extra/"; files = $ordRestFiles }
  )
  Write-Utf8WithoutBom -Path (Join-Path $ordStage "manifest.json") -Content ($ordManifest | ConvertTo-Json -Depth 8)
  $ordConfig = [ordered]@{
    bundle = [ordered]@{
      resources = [ordered]@{ $ordMappingSource = $null; "assets/extra/" = $null }
      windows = [ordered]@{ nsis = [ordered]@{ installerHooks = "target/release/nsis-stage/installer-hooks.nsh" } }
    }
  }
  Write-Utf8WithoutBom -Path (Join-Path $ordStage "tauri.nsis-stage.conf.json") -Content ($ordConfig | ConvertTo-Json -Depth 8)

  $ordHooksPath = Join-Path $ordStage "installer-hooks.nsh"
  Write-Utf8WithoutBom -Path $ordHooksPath -Content (New-StagingInstallerHooksContent -StagedResourceBytes (Get-StagedResourceBytes))
  $ordHooksText = [System.IO.File]::ReadAllText($ordHooksPath, [System.Text.Encoding]::UTF8)
  $ordDeleteLines = @($ordHooksText -split "`r?`n" | Where-Object { $_.StartsWith('  Delete /REBOOTOK ') } | ForEach-Object { $_.Substring('  Delete /REBOOTOK "$INSTDIR\'.Length).TrimEnd('"').Replace('\', '/') })
  $ordRmdirLines = @($ordHooksText -split "`r?`n" | Where-Object { $_.StartsWith('  RMDir /REBOOTOK ') } | ForEach-Object { $_.Substring('  RMDir /REBOOTOK "$INSTDIR\'.Length).TrimEnd('"').Replace('\', '/') })
  Assert-True (($ordDeleteLines -join "`n") -ceq ($ordRelativePaths -join "`n")) "hook Delete lines must follow ordinal order, got: $($ordDeleteLines -join ', ')"
  Assert-True (($ordRmdirLines -join "`n") -ceq ($expectedOrdDirs -join "`n")) "hook RMDir lines must follow depth then ordinal order, got: $($ordRmdirLines -join ', ')"

  $ordValidateOutput = & $hostExe -NoProfile -ExecutionPolicy Bypass -File $ordScript -ValidateOnly
  Assert-True ($LASTEXITCODE -eq 0) "stage-resources.ps1 -ValidateOnly must accept its own ordinal-sorted staging ($LASTEXITCODE): $ordValidateOutput"

  Write-Host "Windows NSIS staging behavior: ok"
} finally {
  Clear-StagingTree -Path $fixtureRoot
  Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
}
