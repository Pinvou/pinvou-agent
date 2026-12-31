param(
  [switch]$ValidateOnly,
  # Behavior-suite seam: dot-source the helpers without running the staging
  # body, the same pattern resolve-runtime.ps1 and init-submodule.ps1 use.
  [switch]$ImportFunctionsOnly
)

$ErrorActionPreference = "Stop"

$tauriRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..\..\..\..")).Path
$configPath = Join-Path $tauriRoot "tauri.conf.json"
$runtimeConfigPath = Join-Path $tauriRoot "target\windows-runtime\tauri.generated.conf.json"
$releaseRoot = Join-Path $tauriRoot "target\release"
$mainBinaryPath = Join-Path $releaseRoot "pinvou3-tauri.exe"
$stagingRoot = Join-Path $releaseRoot "nsis-stage"
$stagingResourcesRoot = Join-Path $stagingRoot "resources"
$stagingConfigPath = Join-Path $stagingRoot "tauri.nsis-stage.conf.json"
$stagingInstallerHooksPath = Join-Path $stagingRoot "installer-hooks.nsh"
$manifestPath = Join-Path $stagingRoot "manifest.json"
$baseInstallerHooksPath = Join-Path $tauriRoot "packaging\windows\nsis\installer-hooks.nsh"
# The generated installer hooks File-reference the VC++ redistributable that
# windows-installer.js stages for build/bundle runs; validate its presence so
# standalone -ValidateOnly runs fail here instead of at makensis.
$vcRedistPath = Join-Path $tauriRoot "target\windows-runtime\nsis\vc_redist\VC_redist.x64.exe"

function Assert-ChildPath {
  param(
    [string]$Root,
    [string]$Path
  )

  $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd('\') + '\'
  $pathFull = [System.IO.Path]::GetFullPath($Path).TrimEnd('\') + '\'
  if (-not $pathFull.StartsWith($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing to use a path outside the staging root: $Path"
  }
}

function Write-Utf8WithoutBom {
  param(
    [string]$Path,
    [string]$Content
  )

  $encoding = New-Object System.Text.UTF8Encoding($false)
  [System.IO.File]::WriteAllText($Path, $Content, $encoding)
}

# Adds the Windows extended-length (\\?\) prefix so .NET Framework file APIs
# skip path normalization; the inverse maps the prefix back by shape (UNC-safe).
# Same pattern as resolve-runtime.ps1's Get-ExtendedPath/Get-PlainPath: plain
# Get-ChildItem -Recurse materializes FileSystemInfo objects through path
# normalization and throws past MAX_PATH, which is exactly where the staged
# node tree lands (npm's bundled node_modules exceeds 260 chars under deep
# workspace roots -- see the Get-LongPathFiles comment in resolve-runtime.ps1).
# Idempotent; accepts only absolute drive/UNC paths -- the staging root is
# always absolute.
function Get-StageExtendedPath {
  param([string]$Path)
  if ([string]::IsNullOrWhiteSpace($Path)) {
    throw "Cannot build an extended path from an empty value"
  }
  # POSIX absolute paths pass through unchanged for cross-platform pwsh tests.
  if ([System.IO.Path]::DirectorySeparatorChar -eq '/' -and $Path.StartsWith('/', [System.StringComparison]::Ordinal)) {
    return $Path
  }
  if ($Path.StartsWith('\\?\', [System.StringComparison]::OrdinalIgnoreCase)) {
    return $Path.Replace('/', '\')
  }
  if ($Path.StartsWith('\\', [System.StringComparison]::Ordinal)) {
    return '\\?\UNC\' + $Path.Substring(2).Replace('/', '\')
  }
  if ($Path -match '^[A-Za-z]:[\\/]') {
    return '\\?\' + $Path.Replace('/', '\')
  }
  throw "Get-StageExtendedPath requires an absolute drive or UNC path: $Path"
}

function Get-PlainStagePath {
  param([string]$Path)
  if ([System.IO.Path]::DirectorySeparatorChar -eq '/' -and $Path.StartsWith('/', [System.StringComparison]::Ordinal)) {
    return $Path
  }
  if ($Path.StartsWith('\\?\UNC\', [System.StringComparison]::OrdinalIgnoreCase)) {
    return '\\' + $Path.Substring(8)
  }
  if ($Path.StartsWith('\\?\', [System.StringComparison]::OrdinalIgnoreCase)) {
    return $Path.Substring(4)
  }
  return $Path
}

# Depth-first walk through the \\?\ device namespace (hidden entries included:
# EnumerateFiles/EnumerateDirectories do not filter on attributes, matching the
# previous Get-ChildItem -Force behavior). Returns unprefixed absolute paths;
# callers strip the staging prefix themselves. Order is not sorted -- the
# callers below keep their previous deterministic sorts.
function Get-StagedTreeEntries {
  param([string]$Root, [switch]$Directories)
  $found = [System.Collections.Generic.List[string]]::new()
  $pendingDirectories = [System.Collections.Generic.Stack[string]]::new()
  $pendingDirectories.Push((Get-StageExtendedPath $Root))
  while ($pendingDirectories.Count -gt 0) {
    $directory = $pendingDirectories.Pop()
    if ($Directories) {
      foreach ($entry in [System.IO.Directory]::EnumerateDirectories($directory, '*')) {
        if (([System.IO.DirectoryInfo]::new($entry).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
          continue
        }
        $found.Add((Get-PlainStagePath $entry))
        $pendingDirectories.Push($entry)
      }
    } else {
      foreach ($entry in [System.IO.Directory]::EnumerateFiles($directory, '*')) {
        $found.Add((Get-PlainStagePath $entry))
      }
      foreach ($entry in [System.IO.Directory]::EnumerateDirectories($directory, '*')) {
        if (([System.IO.DirectoryInfo]::new($entry).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -eq 0) {
          $pendingDirectories.Push($entry)
        }
      }
    }
  }
  return $found
}

# Same \\?\ depth-first walk for SOURCE mapping roots: the runtime overlay maps
# target/windows-runtime/<stageId>/expanded/node/, whose documented 263-char
# depth is exactly the failure plain Get-ChildItem -Recurse cannot survive past
# MAX_PATH (the reason Get-StagedTreeEntries exists for the staged side).
# Returns unprefixed absolute paths, like Get-StagedTreeEntries.
function Get-SourceTreeEntries {
  param([string]$Root)
  $found = [System.Collections.Generic.List[string]]::new()
  $pendingDirectories = [System.Collections.Generic.Stack[string]]::new()
  $pendingDirectories.Push((Get-StageExtendedPath $Root))
  while ($pendingDirectories.Count -gt 0) {
    $directory = $pendingDirectories.Pop()
    foreach ($entry in [System.IO.Directory]::EnumerateFiles($directory, '*')) {
      # robocopy /XJ skips file symlinks as well as directory links: exclude
      # file reparse points here (without following targets) so the mapped
      # source inventory exactly matches robocopy's copy set. Read attributes
      # through the extended entry path so >MAX_PATH entries do not throw.
      try {
        $fileAttrs = ([System.IO.FileInfo]::new($entry)).Attributes
      } catch { continue }
      if (($fileAttrs -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        continue
      }
      $found.Add((Get-PlainStagePath $entry))
    }
    foreach ($entry in [System.IO.Directory]::EnumerateDirectories($directory, '*')) {
      if (([System.IO.DirectoryInfo]::new($entry).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -eq 0) {
        $pendingDirectories.Push($entry)
      }
    }
  }
  return $found
}

# Normalizes a configured destinationSpec to a forward-slash relative path
# (backslashes converted, repeated slashes collapsed, '.' and empty segments
# dropped) so directory and file mappings agree with staged disk paths.
function ConvertTo-NsisRelativeSpec {
  param([string]$Spec)
  $normalized = ([string]$Spec).Replace('\', '/')
  $segments = [System.Collections.Generic.List[string]]::new()
  foreach ($segment in $normalized.Split('/')) {
    if ($segment -eq '' -or $segment -eq '.') { continue }
    $segments.Add($segment)
  }
  return ($segments -join '/')
}

# Ordinal code-unit sorting is culture-independent and deterministic (zero ties),
# matching build.js's byByteOrder (< / > on UTF-16 code units) on every PowerShell
# edition and host culture (Sort-Object uses CurrentCulture word sort where '-'
# and apostrophe carry no primary weight and differs between NLS and ICU).
function Sort-NsisOrdinalStrings {
  param([string[]]$Values)
  $sorted = [string[]]@($Values)
  [Array]::Sort($sorted, [System.Collections.IComparer][System.StringComparer]::Ordinal)
  return $sorted
}

function Get-NsisMappedSourceFiles {
  param([string]$SourcePath, [string]$DestinationSpec)
  $sourcePrefix = $SourcePath.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
  $destinationRelative = ConvertTo-NsisRelativeSpec -Spec $DestinationSpec
  $mapped = @(
    Get-SourceTreeEntries -Root $SourcePath |
      ForEach-Object {
        $relativeSource = $_.Substring($sourcePrefix.Length).Replace('\', '/')
        [string]::Join('/', (@($destinationRelative, $relativeSource) | Where-Object { $_ }))
      }
  )
  return @(Sort-NsisOrdinalStrings -Values $mapped)
}

# Every mapped source key maps to $null so Tauri removes the original resource
# entries instead of enumerating pre-signed staged binaries.
function New-NsisResourceNullOverrides {
  param([string[]]$SourceSpecs)
  $resourceOverrides = [ordered]@{}
  foreach ($sourceSpec in $SourceSpecs) {
    $resourceOverrides[$sourceSpec] = $null
  }
  return $resourceOverrides
}

function Get-NsisStagedRelativeFiles {
  if (-not (Test-Path -LiteralPath $stagingResourcesRoot -PathType Container)) {
    return @()
  }

  $prefix = [System.IO.Path]::GetFullPath($stagingResourcesRoot).TrimEnd('\') + '\'
  $staged = @(
    Get-StagedTreeEntries -Root $stagingResourcesRoot |
      ForEach-Object {
        $_.Substring($prefix.Length).Replace('\', '/')
      }
  )
  return @(Sort-NsisOrdinalStrings -Values $staged)
}

function Get-StagedRelativeDirectories {
  if (-not (Test-Path -LiteralPath $stagingResourcesRoot -PathType Container)) {
    return @()
  }

  $prefix = [System.IO.Path]::GetFullPath($stagingResourcesRoot).TrimEnd('\') + '\'
  $directories = [string[]]@(
    Get-StagedTreeEntries -Root $stagingResourcesRoot -Directories |
      ForEach-Object {
        $_.Substring($prefix.Length).Replace('\', '/')
      }
  )
  [Array]::Sort($directories, [System.Comparison[string]]{
    param([string]$left, [string]$right)
    $depthDifference = $right.Split('/').Count - $left.Split('/').Count
    if ($depthDifference -ne 0) { return $depthDifference }
    return [System.StringComparer]::Ordinal.Compare($left, $right)
  })
  return $directories
}

function Get-StagedResourceBytes {
  if (-not (Test-Path -LiteralPath $stagingResourcesRoot -PathType Container)) {
    return [long]0
  }

  $total = [long]0
  foreach ($path in Get-StagedTreeEntries -Root $stagingResourcesRoot) {
    $total += [long]([System.IO.FileInfo]::new((Get-StageExtendedPath $path))).Length
  }
  return $total
}

function ConvertTo-NsisQuotedLiteral {
  param([string]$Value)

  return $Value.Replace('$', '$$').Replace('"', '$\"')
}

function New-StagingInstallerHooksContent {
  param([long]$StagedResourceBytes)

  if (-not (Test-Path -LiteralPath $baseInstallerHooksPath -PathType Leaf)) {
    throw "Base NSIS installer hooks were not found: $baseInstallerHooksPath"
  }

  $resourceGlob = ConvertTo-NsisQuotedLiteral -Value (Join-Path $stagingResourcesRoot "*.*")
  $stagedResourceSizeKiB = [long][Math]::Ceiling($StagedResourceBytes / 1KB)
  $generatedLines = [System.Collections.Generic.List[string]]::new()
  $generatedLines.Add("; Generated by stage-resources.ps1. Do not edit.")
  $generatedLines.Add(('!define PINVOU_STAGED_RESOURCES_SIZE_KIB {0}' -f $stagedResourceSizeKiB))
  $generatedLines.Add("")
  $generatedLines.Add("!macro PINVOU_INSTALL_STAGED_RESOURCES")
  $generatedLines.Add('  SetOutPath "$INSTDIR"')
  $generatedLines.Add(('  File /a /r "{0}"' -f $resourceGlob))
  $generatedLines.Add("!macroend")
  $generatedLines.Add("")
  $generatedLines.Add("!macro PINVOU_UNINSTALL_STAGED_RESOURCES")

  foreach ($relativeFile in Get-NsisStagedRelativeFiles) {
    $targetPath = ConvertTo-NsisQuotedLiteral -Value $relativeFile.Replace('/', '\')
    $generatedLines.Add(('  Delete /REBOOTOK "$INSTDIR\{0}"' -f $targetPath))
  }
  foreach ($relativeDirectory in Get-StagedRelativeDirectories) {
    $targetPath = ConvertTo-NsisQuotedLiteral -Value $relativeDirectory.Replace('/', '\')
    $generatedLines.Add(('  RMDir /REBOOTOK "$INSTDIR\{0}"' -f $targetPath))
  }
  $generatedLines.Add("!macroend")
  $generatedLines.Add("")

  $baseHooks = [System.IO.File]::ReadAllText($baseInstallerHooksPath, [System.Text.Encoding]::UTF8).TrimStart([char]0xFEFF)
  return (($generatedLines -join "`r`n") + "`r`n" + $baseHooks.TrimEnd() + "`r`n")
}

function Copy-DirectoryContents {
  param(
    [string]$Source,
    [string]$Destination
  )

  # Strip trailing separators so PS 5.1 never hands robocopy a \" quote escape;
  # /XJ keeps robocopy's copy set aligned with the non-descending tree walks.
  $Source = $Source.TrimEnd('\', '/')
  $Destination = $Destination.TrimEnd('\', '/')
  New-Item -ItemType Directory -Path $Destination -Force | Out-Null
  # Clear any prior native exit code before launching robocopy, then read it
  # back on the very next line (before any pipeline runs). Robocopy success
  # codes are 0-7; negative process-crash codes and >=8 both fail.
  $global:LASTEXITCODE = 0
  $robocopyOutput = & robocopy.exe $Source $Destination /E /COPY:DAT /DCOPY:DAT /R:2 /W:1 /XJ /NFL /NDL /NJH /NJS /NP
  $robocopyExitCode = $LASTEXITCODE
  if ($robocopyExitCode -lt 0 -or $robocopyExitCode -ge 8) {
    $robocopyTail = (@($robocopyOutput) | Select-Object -Last 5 | ForEach-Object { "$_" }) -join " | "
    throw "Failed to stage resource directory (robocopy exit code $robocopyExitCode): $Source. Output tail: $robocopyTail"
  }
  $global:LASTEXITCODE = 0
}

function Test-StageReparsePoint {
  param([string]$Path)
  # DirectoryInfo.Attributes stats the entry itself (link attributes on
  # Windows, lstat on Unix), so broken links also report ReparsePoint. On Unix
  # a missing path can surface as Attributes = -1 (all bits set), so exclude -1
  # explicitly rather than testing bits on it.
  try {
    $attributes = [System.IO.DirectoryInfo]::new($Path).Attributes
    if ([int]$attributes -eq -1) {
      return $false
    }
    return (($attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
  } catch {
    return $false
  }
}

function Remove-StageReparseLink {
  param([string]$Entry)
  # Non-recursive Directory.Delete unlinks a junction/symlink without touching
  # its target. Never use recursive deletion on a reparse-point directory.
  try {
    $item = [System.IO.DirectoryInfo]::new($Entry)
    if ($item.Attributes -band [System.IO.FileAttributes]::ReadOnly) {
      $item.Attributes = $item.Attributes -band (-bnot [System.IO.FileAttributes]::ReadOnly)
    }
  } catch { }
  try { [System.IO.Directory]::Delete($Entry, $false) } catch { }
  # Some runtimes resolve the target during non-recursive Delete and throw on
  # a broken link; provider removal without -Recurse unlinks the link itself.
  if (Test-StageReparsePoint -Path $Entry) {
    try { Remove-Item -LiteralPath (Get-PlainStagePath $Entry) -Force -Confirm:$false -ErrorAction Stop } catch { }
  }
}

# Removes a staging tree through the \\?\ device namespace. Plain
# Remove-Item -Recurse materializes every child through path normalization and
# cannot delete the deep staged trees the long-path collection above now
# creates successfully: it fails with path-not-found past MAX_PATH and leaves
# the root behind, which made the next collection abort at the fail-closed
# root-exists check below. Files are made writable first (Remove-Item -Force
# also cleared the read-only attribute; Directory.Delete does not), hidden
# entries are included, and reparse-point directories (children AND the root
# itself) are deleted as links without ever being descended into, so nothing
# outside the tree is touched.
function Clear-StagingTree {
  param([string]$Path)
  $root = Get-StageExtendedPath $Path
  # Inspect the root before Test-Path (which follows links) and before pushing
  # it onto the walk stack: a staging root pre-existing as a junction/symlink
  # must be unlinked as a link, never enumerated into its target.
  if (Test-StageReparsePoint -Path $root) {
    Remove-StageReparseLink -Entry $root
    return
  }
  # A pre-existing regular FILE at the staging root is not a container:
  # Directory.EnumerateFiles on it would throw and the old Remove-Item
  # -Recurse -Force removed such a file, so delete it via the extended path.
  if (-not [System.IO.Directory]::Exists($root) -and [System.IO.File]::Exists($root)) {
    try {
      $rootFile = [System.IO.FileInfo]::new($root)
      if ($rootFile.IsReadOnly) { $rootFile.IsReadOnly = $false }
      [System.IO.File]::Delete($root)
    } catch { }
    if ([System.IO.File]::Exists($root)) {
      throw "Failed to clear the staging file root: $Path"
    }
    return
  }
  if (-not (Test-Path -LiteralPath $Path)) {
    return
  }
  $files = [System.Collections.Generic.List[string]]::new()
  $directories = [System.Collections.Generic.List[string]]::new()
  $reparseDirectories = [System.Collections.Generic.List[string]]::new()
  $pendingDirectories = [System.Collections.Generic.Stack[string]]::new()
  $pendingDirectories.Push($root)
  while ($pendingDirectories.Count -gt 0) {
    $directory = $pendingDirectories.Pop()
    $directories.Add($directory)
    foreach ($entry in [System.IO.Directory]::EnumerateFiles($directory, '*')) {
      $files.Add($entry)
    }
    foreach ($entry in [System.IO.Directory]::EnumerateDirectories($directory, '*')) {
      if (([System.IO.DirectoryInfo]::new($entry).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        # Unlink the link itself, never its target; collection walks also skip
        # reparse-point directories so they are not part of the staged set.
        $reparseDirectories.Add($entry)
      } else {
        $pendingDirectories.Push($entry)
      }
    }
  }
  # Per-entry try/catch: one locked entry must not abort unrelated deletions.
  # Leftovers stay on disk and trip the caller's fail-closed root-exists check.
  foreach ($entry in $reparseDirectories) {
    Remove-StageReparseLink -Entry $entry
  }
  foreach ($entry in $files) {
    try {
      $item = [System.IO.FileInfo]::new($entry)
      if ($item.IsReadOnly) {
        $item.IsReadOnly = $false
      }
      [System.IO.File]::Delete($entry)
    } catch { }
  }
  # Longest path first so children always precede their parents; root deleted once below.
  foreach ($entry in ($directories | Where-Object { $_ -ne $root } | Sort-Object { $_.Length } -Descending)) {
    try {
      $item = [System.IO.DirectoryInfo]::new($entry)
      if ($item.Attributes -band [System.IO.FileAttributes]::ReadOnly) {
        $item.Attributes = $item.Attributes -band (-bnot [System.IO.FileAttributes]::ReadOnly)
      }
      [System.IO.Directory]::Delete($entry, $false)
    } catch { }
  }
  try { [System.IO.Directory]::Delete($root, $false) } catch { }
}

if ($ImportFunctionsOnly) {
  return
}

if ($ValidateOnly) {
  foreach ($requiredPath in @($mainBinaryPath, $stagingResourcesRoot, $stagingConfigPath, $stagingInstallerHooksPath, $manifestPath)) {
    if (-not (Test-Path -LiteralPath $requiredPath)) {
      throw "NSIS staging is incomplete. Run 'npm run build:nsis:stage' first. Missing: $requiredPath"
    }
  }
  if (-not (Test-Path -LiteralPath $vcRedistPath)) {
    throw "NSIS staging is incomplete: the VC++ redistributable is missing. Run 'npm run build:nsis:stage' first (build.js stages it): $vcRedistPath"
  }

  $manifestJson = [System.IO.File]::ReadAllText($manifestPath, [System.Text.Encoding]::UTF8)
  try {
    $manifest = ConvertFrom-Json -InputObject $manifestJson
  } catch {
    # Windows PowerShell 5.1's ConvertFrom-Json raises MaxJsonLength to
    # Int32.MaxValue, so realistic staged manifests do not hit the 2 MB
    # default of a standalone JavaScriptSerializer. Name the parse failure
    # and give actionable regeneration guidance on both PowerShell editions.
    throw "NSIS staging manifest.json could not be parsed ($($_.Exception.Message)). Run 'npm run build:nsis:stage' to regenerate the staged manifest."
  }
  if ([int]$manifest.schemaVersion -ne 3) {
    throw "NSIS staging manifest schema is outdated. Run 'npm run build:nsis:stage' again."
  }
  if ([string]$manifest.installerHooks -ne "target/release/nsis-stage/installer-hooks.nsh") {
    throw "NSIS staging manifest does not reference the generated installer hooks."
  }
  $expectedFiles = @($manifest.files | Sort-Object)
  $mappedFiles = @($manifest.mappings | ForEach-Object { @($_.files) } | Sort-Object)
  if (@($mappedFiles).Count -ne @($expectedFiles).Count -or @(Compare-Object -CaseSensitive -ReferenceObject $expectedFiles -DifferenceObject $mappedFiles).Count -ne 0) {
    throw "NSIS staging mapping inventory does not exactly cover the staged file set."
  }
  $actualFiles = @(Get-NsisStagedRelativeFiles)
  $difference = @(Compare-Object -CaseSensitive -ReferenceObject $expectedFiles -DifferenceObject $actualFiles)
  if ($difference.Count -ne 0) {
    $preview = ($difference | Select-Object -First 10 | ForEach-Object { "$($_.SideIndicator) $($_.InputObject)" }) -join "; "
    throw "NSIS staging file set changed after collection. Run 'npm run build:nsis:stage' again. Differences: $preview"
  }

  $actualStagedBytes = Get-StagedResourceBytes
  $expectedInstallerHooks = New-StagingInstallerHooksContent -StagedResourceBytes $actualStagedBytes
  $actualInstallerHooks = [System.IO.File]::ReadAllText($stagingInstallerHooksPath, [System.Text.Encoding]::UTF8)
  if ($actualInstallerHooks -ne $expectedInstallerHooks) {
    throw "NSIS staging installer hooks changed after collection. Run 'npm run build:nsis:stage' again."
  }

  $stagingConfigJson = [System.IO.File]::ReadAllText($stagingConfigPath, [System.Text.Encoding]::UTF8)
  $stagingConfig = ConvertFrom-Json -InputObject $stagingConfigJson
  if ([string]$stagingConfig.bundle.windows.nsis.installerHooks -ne "target/release/nsis-stage/installer-hooks.nsh") {
    throw "NSIS staging config does not reference the generated installer hooks."
  }
  $resourceProperties = @($stagingConfig.bundle.resources.PSObject.Properties)
  $expectedResourceSources = @($manifest.mappings | ForEach-Object { [string]$_.source } | Sort-Object)
  $actualResourceSources = @($resourceProperties | ForEach-Object { $_.Name } | Sort-Object)
  $resourceSourceDifference = @(Compare-Object -ReferenceObject $expectedResourceSources -DifferenceObject $actualResourceSources)
  if ($resourceSourceDifference.Count -ne 0 -or @($resourceProperties | Where-Object { $null -ne $_.Value }).Count -ne 0) {
    throw "NSIS staging config must only remove the original Tauri resource mappings."
  }

  Write-Host ("Validated NSIS staging: {0} resource files" -f $actualFiles.Count)
  exit 0
}

if (-not (Test-Path -LiteralPath $mainBinaryPath -PathType Leaf)) {
  throw "Release executable not found. Run the Tauri --no-bundle build first: $mainBinaryPath"
}

$configJson = [System.IO.File]::ReadAllText($configPath, [System.Text.Encoding]::UTF8)
$config = ConvertFrom-Json -InputObject $configJson
if (-not (Test-Path -LiteralPath $runtimeConfigPath -PathType Leaf)) {
  throw "Windows runtime staging config is missing. Run src-tauri/packaging/windows/runtime/scripts/stage-runtime.ps1 first: $runtimeConfigPath"
}
$runtimeConfigJson = [System.IO.File]::ReadAllText($runtimeConfigPath, [System.Text.Encoding]::UTF8)
$runtimeConfig = ConvertFrom-Json -InputObject $runtimeConfigJson
if ($null -eq $config.bundle.resources -or $null -eq $runtimeConfig.bundle.resources) {
  throw "bundle.resources is missing from $configPath or $runtimeConfigPath"
}
$resourceProperties = @($config.bundle.resources.PSObject.Properties) + @($runtimeConfig.bundle.resources.PSObject.Properties)
if ($resourceProperties.Count -eq 0) {
  throw "No bundle.resources mappings were found in $configPath"
}

Assert-ChildPath -Root $releaseRoot -Path $stagingRoot
Clear-StagingTree -Path $stagingRoot
if (Test-Path -LiteralPath $stagingRoot) {
  throw "Failed to clear the NSIS staging root (a staged file may be locked): $stagingRoot"
}
New-Item -ItemType Directory -Path $stagingResourcesRoot -Force | Out-Null

# Tauri merges --config values into tauri.conf.json. Null removes each original
# source entry so Tauri never enumerates or verifies pre-signed staged binaries.
$resourceOverrides = New-NsisResourceNullOverrides -SourceSpecs @($resourceProperties | ForEach-Object { [string]$_.Name })
$mappingManifest = @()

foreach ($property in $resourceProperties) {
  $sourceSpec = [string]$property.Name
  $destinationSpec = [string]$property.Value

  if ($sourceSpec -match '[*?\[]') {
    throw "Glob resource mappings are not supported by the NSIS staging script: $sourceSpec"
  }

  $sourcePath = [System.IO.Path]::GetFullPath((Join-Path $tauriRoot $sourceSpec))
  # Runtime overlay source keys end in a trailing separator; a trailing
  # backslash before the closing quote corrupts the native robocopy argument
  # on Windows PowerShell 5.1 (the \" is parsed as a literal quote), so strip
  # it before any native invocation. robocopy /E copies the directory itself.
  $sourcePath = $sourcePath.TrimEnd('\', '/')
  if (-not (Test-Path -LiteralPath $sourcePath)) {
    throw "Configured bundle resource does not exist: $sourceSpec ($sourcePath)"
  }

  $destinationPath = [System.IO.Path]::GetFullPath((Join-Path $stagingResourcesRoot $destinationSpec))
  $destinationPath = $destinationPath.TrimEnd('\', '/')
  Assert-ChildPath -Root $stagingResourcesRoot -Path $destinationPath

  if (Test-Path -LiteralPath $sourcePath -PathType Container) {
    $mappingFiles = @(Get-NsisMappedSourceFiles -SourcePath $sourcePath -DestinationSpec $destinationSpec)
    Copy-DirectoryContents -Source $sourcePath -Destination $destinationPath
  } else {
    $mappingFiles = @(ConvertTo-NsisRelativeSpec -Spec $destinationSpec)
    $destinationParent = Split-Path -Parent $destinationPath
    New-Item -ItemType Directory -Path $destinationParent -Force | Out-Null
    Copy-Item -LiteralPath $sourcePath -Destination $destinationPath -Force
  }

  $mappingManifest += [ordered]@{
    source = $sourceSpec
    destination = $destinationSpec
    files = $mappingFiles
  }
}

$stagedFiles = @(Get-NsisStagedRelativeFiles)
$stagedBytes = Get-StagedResourceBytes

$stagingInstallerHooks = New-StagingInstallerHooksContent -StagedResourceBytes $stagedBytes
Write-Utf8WithoutBom -Path $stagingInstallerHooksPath -Content $stagingInstallerHooks

$stagingConfig = [ordered]@{
  bundle = [ordered]@{
    resources = $resourceOverrides
    windows = [ordered]@{
      nsis = [ordered]@{
        installerHooks = "target/release/nsis-stage/installer-hooks.nsh"
      }
    }
  }
}
Write-Utf8WithoutBom -Path $stagingConfigPath -Content ($stagingConfig | ConvertTo-Json -Depth 8)

$mappedStagedFiles = @($mappingManifest | ForEach-Object { @($_.files) } | Sort-Object)
if ($mappedStagedFiles.Count -ne $stagedFiles.Count -or @(Compare-Object -CaseSensitive -ReferenceObject $stagedFiles -DifferenceObject $mappedStagedFiles).Count -ne 0) {
  throw "NSIS resource mappings must exactly cover every staged file."
}

$manifest = [ordered]@{
  schemaVersion = 3
  generatedAtUtc = [DateTime]::UtcNow.ToString("o")
  appVersion = [string]$config.version
  mainBinary = "target/release/pinvou3-tauri.exe"
  installerHooks = "target/release/nsis-stage/installer-hooks.nsh"
  resourceFileCount = $stagedFiles.Count
  resourceBytes = [long]$stagedBytes
  mappings = $mappingManifest
  files = $stagedFiles
}
try {
  $manifestJson = $manifest | ConvertTo-Json -Depth 8
} catch {
  # Same as the -ValidateOnly parser above: keep the failure named and
  # actionable without claiming an inaccurate 2 MB cmdlet size cap.
  throw "NSIS staging manifest.json could not be serialized ($($_.Exception.Message)). Inspect the staged resource inventory and run 'npm run build:nsis:stage' again."
}
Write-Utf8WithoutBom -Path $manifestPath -Content $manifestJson

Write-Host ("Collected NSIS resources: {0} files ({1:N2} MiB)" -f $stagedFiles.Count, ($stagedBytes / 1MB))
Write-Host "Staging directory: $stagingRoot"
Write-Host "Main executable: $mainBinaryPath"
