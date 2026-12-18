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
  # The deep CREATION itself goes through the \?\ extended namespace
  # (round-9 review P2): a plain New-Item/WriteAllText past MAX_PATH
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
  # as missing on hosts without the long-path opt-in (round-9 review P2 --
  # the same host dependence the fixture creation had).
  Assert-True ([System.IO.File]::Exists((Get-StageExtendedPath $stageThree.LeafPath))) "the repeat collection must rebuild into the cleared root"
  Clear-StagingTree -Path $stageThree.RootPath
  Assert-True (-not (Test-Path -LiteralPath $stageThree.RootPath)) "the repeat collection at the same path must clear again"

  # An absent path is a no-op, matching the old SilentlyContinue semantics.
  Clear-StagingTree -Path $stageThree.RootPath

  Write-Host "Windows NSIS staging behavior: ok"
} finally {
  Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
}
