param(
  [ValidateSet("Validate", "Stage", "StageOnnx")]
  [string]$Mode = "Stage",
  [string]$RuntimeRoot = "",
  [string]$LockFile = "",
  [switch]$Force,
  [switch]$ImportFunctionsOnly
)

$ErrorActionPreference = "Stop"

# Dot-source the shared library before the first module-dependent cmdlet: it
# restores the Windows PowerShell module path that a pwsh-parented 5.1
# process loses, and Add-Type itself cannot autoload without it.
. (Join-Path $PSScriptRoot "runtime-manifest-contract.ps1")
Add-Type -AssemblyName System.IO.Compression.FileSystem

$tauriRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..\..")).Path
$appRoot = (Resolve-Path (Join-Path $tauriRoot "..")).Path
$repoRoot = (Resolve-Path (Join-Path $appRoot "..")).Path
$defaultLockFile = Join-Path $tauriRoot "config\platforms\windows\runtime\x86_64.lock.json"
$generatedConfigPath = Join-Path $tauriRoot "target\windows-runtime\tauri.generated.conf.json"
$runtimeDescriptorPath = Join-Path $tauriRoot "target\windows-runtime\runtime-descriptor.json"
$onnxDevDescriptorPath = Join-Path $tauriRoot "target\windows-runtime\onnx-dev-descriptor.json"
$stagingParent = Join-Path $tauriRoot "target\windows-runtime"
$sourceVerificationMarkerPath = Join-Path $stagingParent ".verified-lock"
$resolverLockPath = Join-Path $stagingParent ".resolver.lock"
# v5: binds the stage-manifest digest and stagedFiles trust anchor into the
# verification marker (v2 predates both). The bump intentionally invalidates
# every pre-existing marker so old caches fall back to full re-verification.
$verificationSchemaVersion = 5
$stageManifestSchemaVersion = 2

if ([string]::IsNullOrWhiteSpace($LockFile)) {
  $LockFile = $defaultLockFile
}
if (-not (Test-Path -LiteralPath $LockFile -PathType Leaf)) {
  throw "Windows runtime lock manifest not found: $LockFile"
}
# Resolve against the process CWD (the historical Test-Path/Get-Content
# semantics) into an absolute path: Get-Sha256 consumes the lock file through
# the \\?\ namespace, which only accepts absolute drive/UNC forms.
$LockFile = (Resolve-Path -LiteralPath $LockFile).ProviderPath
$lock = Get-Content -LiteralPath $LockFile -Raw -Encoding UTF8 | ConvertFrom-Json
if ([int]$lock.schemaVersion -ne 2 -or [string]$lock.source.type -ne "git-submodule") {
  throw "Unsupported Windows runtime lock schema or source type."
}
$vcMinimumVersionText = [string]$lock.vcRedist.minimumVersion
if ($vcMinimumVersionText -notmatch '^\d+\.\d+\.\d+\.\d+$') {
  throw "Windows runtime lock must declare vcRedist.minimumVersion as a four-part version."
}
try {
  $vcMinimumVersion = [System.Version]$vcMinimumVersionText
} catch {
  throw "Windows runtime lock contains an invalid VC++ minimum version: $vcMinimumVersionText"
}
if ([string]::IsNullOrWhiteSpace($RuntimeRoot)) {
  $runtimeRootFromEnvironment = [Environment]::GetEnvironmentVariable("PINVOU3_WINDOWS_RUNTIME_ROOT")
  if (-not [string]::IsNullOrWhiteSpace($runtimeRootFromEnvironment)) {
    $RuntimeRoot = $runtimeRootFromEnvironment
  } else {
    $RuntimeRoot = Join-Path $repoRoot ([string]$lock.source.path).Replace('/', '\')
  }
}
$RuntimeRoot = [System.IO.Path]::GetFullPath($RuntimeRoot)
$stageId = ([string]$lock.source.commit).Substring(0, 12) + "-" + ([string]$lock.manifest.sha256).Substring(0, 12)
$stagingRoot = Join-Path $stagingParent $stageId
$stageManifestPath = Join-Path $stagingRoot ".stage-manifest.json"

function Write-Utf8WithoutBom {
  param([string]$Path, [string]$Content)
  $parent = Split-Path -Parent $Path
  if ($parent) {
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
  }
  $encoding = New-Object System.Text.UTF8Encoding($false)
  [System.IO.File]::WriteAllText($Path, $Content, $encoding)
}

function Write-Utf8Atomically {
  param([string]$Path, [string]$Content)

  $parent = Split-Path -Parent $Path
  if ($parent) {
    New-Item -ItemType Directory -Path $parent -Force | Out-Null
  }
  $temporaryPath = Join-Path $parent ("." + [System.IO.Path]::GetFileName($Path) + ".tmp-" + [System.Guid]::NewGuid().ToString("N"))
  try {
    Write-Utf8WithoutBom -Path $temporaryPath -Content $Content
    if (Test-Path -LiteralPath $Path -PathType Leaf) {
      # ReplaceFile() swaps the destination in one atomic operation, so the
      # unlocked descriptor readers (describeWindowsRuntime and the ONNX dev
      # reader in scripts/tauri/windows-runtime.js) never observe the file
      # missing. Move-Item -Force deletes the destination before renaming the
      # replacement into place, which re-opens exactly that window on every
      # re-stage. PowerShell turns a plain $null argument into an empty
      # string for a .NET string parameter, and Replace would then resolve
      # "" as the backup path and fail; NullString passes a real null.
      [System.IO.File]::Replace($temporaryPath, $Path, [NullString]::Value)
    } else {
      [System.IO.File]::Move($temporaryPath, $Path)
    }
  } finally {
    Remove-Item -LiteralPath $temporaryPath -Force -ErrorAction SilentlyContinue
  }
}

# Adds the Windows extended-length (\\?\) prefix so .NET Framework file APIs
# skip path normalization: normalization caps paths at MAX_PATH (260) and
# throws DirectoryNotFound/PathTooLong past it, which is exactly where the
# staged node tree lands on the self-hosted windows-heavy runners (a 63-char
# workspace root plus npm's bundled node_modules reaches 263 chars; runs
# 41809813991/41854498430/41977103388 all died on the same field_behavior.js
# path). Idempotent; accepts only absolute drive/UNC paths -- every staging
# root in this script is absolute.
function Get-ExtendedPath {
  param([string]$Path)
  if ([string]::IsNullOrWhiteSpace($Path)) {
    throw "Cannot build an extended path from an empty value"
  }
  # POSIX absolute paths pass through unchanged so cross-platform pwsh
  # behavior tests can call the same helpers on macOS/Linux.
  if ([System.IO.Path]::DirectorySeparatorChar -eq '/' -and $Path.StartsWith('/', [System.StringComparison]::Ordinal)) {
    return $Path
  }
  # Fold '.'/'..' segments and duplicate separators in plain Win32 namespace
  # BEFORE adding \\?\. Extended device paths bypass Win32 normalization: a
  # path like '\\?\C:\\root\\.\\stage\\file' looks for a literal '.' child and
  # misses the real file (breaking File.Exists and hashing on root variants
  # containing '.\'). ConvertTo-LexicalFullPath strips any existing '\\?\'
  # prefix by shape and normalizes lexically without Path.GetFullPath, which
  # also keeps this helper idempotent and UNC-safe (\\?\UNC\server\share).
  $plainPath = ConvertTo-LexicalFullPath -Path $Path -WindowsStyle $true
  if ($plainPath.StartsWith('\\', [System.StringComparison]::Ordinal)) {
    return '\\?\UNC\' + $plainPath.Substring(2)
  }
  if ($plainPath -match '^[A-Za-z]:') {
    return '\\?\' + $plainPath
  }
  throw "Get-ExtendedPath requires an absolute drive or UNC path: $Path"
}

# Inverse of Get-ExtendedPath: maps a \\?\-prefixed path back to its plain
# Win32 form. The prefix must be stripped by shape, not by a fixed offset:
# \\?\UNC\server\share maps back to \\server\share while \\?\C:\ maps back
# to C:\, and a blind Substring(4) would corrupt UNC results into an
# invalid "UNC\server\share" form.
function Get-PlainPath {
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

# Pure lexical absolute-path normalization without Path.GetFullPath: on Windows
# PowerShell 5.1 (.NET Framework BlockLongPaths) GetFullPath on an unprefixed
# path past MAX_PATH throws PathTooLongException, whereas on a \\?\ device path
# it skips '.'/'..' collapsing. Strip the device prefix by shape (UNC-safe),
# anchor relative inputs on the current directory, and fold '.'/'..' segments
# purely in string space so deep staged children normalize cleanly. Relative
# paths and device prefixes preserve their namespace semantics: the returned
# form is always unprefixed (Get-ExtendedPath re-adds the prefix at I/O sites).
function ConvertTo-LexicalFullPath {
  param(
    [string]$Path,
    [bool]$WindowsStyle = ([System.IO.Path]::DirectorySeparatorChar -eq '\' -or $Path.StartsWith('\', [System.StringComparison]::Ordinal) -or $Path -match '^[A-Za-z]:[\\/]')
  )
  if ([string]::IsNullOrWhiteSpace($Path)) {
    throw "Cannot normalize an empty path"
  }
  $sep = if ($WindowsStyle) { '\' } else { '/' }
  $plain = $Path
  if ($plain.StartsWith('\\?\UNC\', [System.StringComparison]::OrdinalIgnoreCase)) {
    $plain = '\\' + $plain.Substring(8)
  } elseif ($plain.StartsWith('\\?\', [System.StringComparison]::OrdinalIgnoreCase)) {
    $plain = $plain.Substring(4)
  }
  if ($WindowsStyle) {
    $plain = $plain.Replace('/', '\')
  }

  $prefix = ''
  $rest = $plain
  if ($WindowsStyle) {
    if ($plain.StartsWith('\\', [System.StringComparison]::Ordinal)) {
      # UNC path: pin the \\server\share root and fold only the tail.
      $unc = $plain.TrimStart('\')
      $serverEnd = $unc.IndexOf('\')
      if ($serverEnd -gt 0) {
        $afterServer = $unc.Substring($serverEnd + 1)
        $shareEnd = $afterServer.IndexOf('\')
        if ($shareEnd -ge 0) {
          $prefix = '\\' + $unc.Substring(0, $serverEnd) + '\' + $afterServer.Substring(0, $shareEnd) + '\'
          $rest = $afterServer.Substring($shareEnd + 1)
        } else {
          $prefix = '\\' + $unc + '\'
          $rest = ''
        }
      } else {
        $prefix = '\\' + $unc + '\'
        $rest = ''
      }
    } elseif ($plain -match '^[A-Za-z]:') {
      $prefix = $plain.Substring(0, 2) + '\'
      $rest = $plain.Substring(2).TrimStart('\')
    } else {
      $plainCwd = ([Environment]::CurrentDirectory).Replace('/', '\').TrimEnd('\')
      if ($plain.StartsWith('\', [System.StringComparison]::Ordinal)) {
        $driveRoot = [System.IO.Path]::GetPathRoot($plainCwd)
        $plain = $driveRoot + $plain.TrimStart('\')
      } else {
        $plain = $plainCwd + '\' + $plain
      }
      return (ConvertTo-LexicalFullPath -Path $plain -WindowsStyle $true)
    }
  } else {
    if ($plain.StartsWith('/', [System.StringComparison]::Ordinal)) {
      $prefix = '/'
      $rest = $plain.TrimStart('/')
    } else {
      $plainCwd = ([Environment]::CurrentDirectory).TrimEnd('/')
      return (ConvertTo-LexicalFullPath -Path ($plainCwd + '/' + $plain) -WindowsStyle $false)
    }
  }

  $segments = [System.Collections.Generic.List[string]]::new()
  foreach ($segment in $rest.Split([char[]]@($sep), [System.StringSplitOptions]::None)) {
    if ($segment -eq '' -or $segment -eq '.') { continue }
    if ($segment -eq '..') {
      if ($segments.Count -gt 0) { $segments.RemoveAt($segments.Count - 1) }
      continue
    }
    $segments.Add($segment)
  }
  if ($segments.Count -eq 0) {
    if ($prefix.Length -gt 1 -and $prefix.EndsWith($sep, [System.StringComparison]::Ordinal) -and -not $prefix.EndsWith(':\', [System.StringComparison]::Ordinal)) {
      return $prefix.TrimEnd($sep)
    }
    return $prefix
  }
  return $prefix + ($segments -join $sep)
}

# Depth-first file walk that enumerates through the \\?\ device namespace:
# plain Get-ChildItem -Recurse materializes FileInfo objects through path
# normalization and throws past MAX_PATH. Returns unprefixed absolute paths;
# callers re-add the prefix via Get-ExtendedPath when handing paths to .NET
# file APIs. Order is not sorted -- callers that need deterministic output
# sort the relative paths themselves.
function Get-LongPathFiles {
  param([string]$Root)
  $files = [System.Collections.Generic.List[string]]::new()
  $pendingDirectories = [System.Collections.Generic.Stack[string]]::new()
  # Normalize dot segments in plain Win32 namespace BEFORE adding \\?\: Windows
  # does not collapse . / .. segments behind a \\?\ device prefix. Lexical
  # folding avoids unprefixed GetFullPath throwing on a deep root past MAX_PATH.
  $plainRoot = ConvertTo-LexicalFullPath $Root
  # Check existence/container kind via .NET on the canonical extended root,
  # never Test-Path on raw $Root (PS 5.1 provider mangles \\?\ paths).
  if (-not [System.IO.Directory]::Exists((Get-ExtendedPath $plainRoot))) {
    return $files
  }
  $pendingDirectories.Push((Get-ExtendedPath $plainRoot))
  while ($pendingDirectories.Count -gt 0) {
    $directory = $pendingDirectories.Pop()
    foreach ($entry in [System.IO.Directory]::EnumerateFiles($directory, '*')) {
      $files.Add((Get-PlainPath $entry))
    }
    foreach ($entry in [System.IO.Directory]::EnumerateDirectories($directory, '*')) {
      # Never descend into junctions/symlinks: files outside the root must not
      # enter the staged-file inventory or hash pass.
      if (([System.IO.DirectoryInfo]::new($entry).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -eq 0) {
        $pendingDirectories.Push($entry)
      }
    }
  }
  return $files
}

# Long-path-safe tree removal for Windows PowerShell 5.1: pure-.NET bottom-up
# deletion over the \\?\ device namespace avoids native robocopy's default
# million-retry / 30s backoff (which can park a caller holding .resolver.lock
# for days on one locked file) and avoids /MIR junction-purge behavior.
# Reparse-point directories are unlinked as links, never descended into.
function Remove-TreeLongPath {
  param([string]$Path, [switch]$MissingOk)
  $extendedRoot = Get-ExtendedPath $Path
  $root = $extendedRoot.TrimEnd('\', '/')
  if ([string]::IsNullOrEmpty($root)) { $root = $extendedRoot }
  # Check the root itself before Test-Path -PathType Container or enumeration:
  # both follow a directory symlink/junction into its target. Unlink a root
  # reparse point only (never descend into its target), tolerating dangling
  # links as well. File.GetAttributes returns link attributes without
  # following and throws on missing paths (DirectoryInfo.Attributes yields -1
  # on missing paths, whose bits would all test true).
  $rootAttributes = $null
  try {
    $candidateAttributes = [System.IO.File]::GetAttributes($root)
    if (($candidateAttributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
      $rootAttributes = $candidateAttributes
    }
  } catch { }
  if ($null -ne $rootAttributes) {
    try {
      if ([System.IO.Directory]::Exists($root)) {
        if (($rootAttributes -band [System.IO.FileAttributes]::ReadOnly) -ne 0) {
          [System.IO.DirectoryInfo]::new($root).Attributes = $rootAttributes -band (-bnot [System.IO.FileAttributes]::ReadOnly)
        }
        [System.IO.Directory]::Delete($root, $false)
      } else {
        [System.IO.File]::Delete($root)
      }
    } catch { }
    if (Test-Path -LiteralPath $Path) {
      throw "Windows runtime staging cleanup could not remove link root: $Path"
    }
    return
  }
  # A pre-existing regular FILE at the staging root is a non-container target:
  # Test-Path -PathType Container reports it as absent, which used to leave it
  # behind (or throw missing) instead of removing it like Remove-Item -Force did.
  if (-not [System.IO.Directory]::Exists($root)) {
    if ([System.IO.File]::Exists($root)) {
      try {
        $rootFile = [System.IO.FileInfo]::new($root)
        if ($rootFile.IsReadOnly) { $rootFile.IsReadOnly = $false }
        [System.IO.File]::Delete($root)
      } catch { }
      if (-not [System.IO.File]::Exists($root)) {
        return
      }
      throw "Windows runtime staging cleanup could not remove file root: $Path"
    }
    if ($MissingOk) {
      return
    }
    throw "Windows runtime staging cleanup target is missing: $Path"
  }
  $files = [System.Collections.Generic.List[string]]::new()
  $directories = [System.Collections.Generic.List[string]]::new()
  $reparseDirectories = [System.Collections.Generic.List[string]]::new()
  $pendingDirectories = [System.Collections.Generic.Stack[string]]::new()
  $pendingDirectories.Push($root)
  while ($pendingDirectories.Count -gt 0) {
    $directory = $pendingDirectories.Pop()
    foreach ($entry in [System.IO.Directory]::EnumerateFiles($directory, '*')) {
      $files.Add($entry)
    }
    foreach ($entry in [System.IO.Directory]::EnumerateDirectories($directory, '*')) {
      if (([System.IO.DirectoryInfo]::new($entry).Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        $reparseDirectories.Add($entry)
      } else {
        $directories.Add($entry)
        $pendingDirectories.Push($entry)
      }
    }
  }
  # Per-entry try/catch: one locked file must not skip deleting every remaining
  # entry; the root-exists check below still fails closed on leftovers.
  foreach ($entry in $reparseDirectories) {
    try { [System.IO.Directory]::Delete($entry, $false) } catch { }
  }
  foreach ($entry in $files) {
    try {
      $item = [System.IO.FileInfo]::new($entry)
      if ($item.IsReadOnly) { $item.IsReadOnly = $false }
      [System.IO.File]::Delete($entry)
    } catch { }
  }
  foreach ($entry in ($directories | Sort-Object { $_.Length } -Descending)) {
    try {
      $item = [System.IO.DirectoryInfo]::new($entry)
      if ($item.Attributes -band [System.IO.FileAttributes]::ReadOnly) {
        $item.Attributes = $item.Attributes -band (-bnot [System.IO.FileAttributes]::ReadOnly)
      }
      [System.IO.Directory]::Delete($entry, $false)
    } catch { }
  }
  try { [System.IO.Directory]::Delete($root, $false) } catch { }
  if ([System.IO.Directory]::Exists($root)) {
    throw "Windows runtime staging cleanup could not remove: $Path"
  }
}

# Long-path-safe archive extraction for Windows PowerShell 5.1:
# ZipFile.ExtractToDirectory normalizes every target path and throws
# PathTooLongException past MAX_PATH (extraction targets are TEMP plus the
# archive's relative depth -- the node archive's npm tree sits close enough
# to the 260 cliff that deep TEMP roots or fixtures cross it, proven by the
# cache-behavior deep fixture). Walk the entries manually and materialize
# each directory/file through the \\?\ namespace instead. Containment is
# still enforced per entry: an entry escaping the destination -- or carrying
# '..' traversal segments, which GetFullPath no longer collapses on device
# paths -- fails the Assert-ChildPath check.
function Expand-ZipArchiveLongPath {
  param([string]$ZipPath, [string]$Destination)
  $plainDestination = ConvertTo-LexicalFullPath $Destination
  $destSep = if ($plainDestination.StartsWith('/', [System.StringComparison]::Ordinal)) { '/' } else { '\' }
  $destPrefix = $plainDestination.TrimEnd('\', '/') + $destSep
  $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
  try {
    foreach ($entry in $archive.Entries) {
      # Join lexically off the canonical plain destination rather than
      # Join-Path on a possibly \\?\\-prefixed Destination (provider paths).
      $entryTargetPath = $destPrefix + $entry.FullName.Replace('/', $destSep)
      Assert-ChildPath -Root $Destination -Path $entryTargetPath
      if ([string]::IsNullOrEmpty($entry.Name)) {
        # Directory entries carry an empty Name; file entries create their
        # parent directories below, so this only materializes explicit ones.
        [void][System.IO.Directory]::CreateDirectory((Get-ExtendedPath $entryTargetPath))
        continue
      }
      # GetDirectoryName must run on the \\?\ form: with the plain path, a
      # Windows PowerShell 5.1 host using UseLegacyPathHandling=false plus
      # BlockLongPaths=true normalizes the argument and throws past MAX_PATH
      # before the extended creation or extraction below can run. Device
      # paths skip normalization, and the resulting parent is stripped back
      # to the plain shape so the CreateDirectory/ExtractToFile consumers
      # keep their previous inputs unchanged.
      $parentDirectory = Get-PlainPath ([System.IO.Path]::GetDirectoryName((Get-ExtendedPath $entryTargetPath)))
      if (-not [string]::IsNullOrEmpty($parentDirectory)) {
        [void][System.IO.Directory]::CreateDirectory((Get-ExtendedPath $parentDirectory))
      }
      [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Get-ExtendedPath $entryTargetPath), $true)
    }
  } finally {
    $archive.Dispose()
  }
}

function Assert-ChildPath {
  param([string]$Root, [string]$Path)
  if ([string]::IsNullOrWhiteSpace($Root) -or [string]::IsNullOrWhiteSpace($Path)) {
    throw "Expected non-empty root and child paths. Root='$Root' Path='$Path'"
  }
  # Traversal segments are refused outright: an interior '..' in archive entry
  # names or manifest-derived paths must never reach containment at all.
  # ConvertTo-LexicalFullPath strips any \\?\ device prefix by shape and folds
  # segments purely in string space, so unprefixed children past MAX_PATH never
  # hit PS 5.1's MAX_PATH-bound Path.GetFullPath and both sides compare in one
  # plain namespace (an explicitly extended root or child is not mis-rejected).
  if (($Path -split '[\\/]') -contains '..') {
    throw "Refusing to use a path with traversal segments: $Path"
  }
  $rootNorm = ConvertTo-LexicalFullPath $Root
  $sep = if ($rootNorm.StartsWith('/', [System.StringComparison]::Ordinal)) { '/' } else { '\' }
  $rootFull = $rootNorm.TrimEnd('\', '/') + $sep
  $pathFull = ConvertTo-LexicalFullPath $Path
  if (-not $pathFull.StartsWith($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing to use a path outside the expected root: $Path"
  }
}

function Get-RelativeStagePath {
  param([string]$Root, [string]$Path)
  # Same namespace unification as Assert-ChildPath: lexical normalization
  # strips \\?\ by shape and folds '.' segments without unprefixed GetFullPath
  # (which throws past MAX_PATH on Windows PowerShell 5.1), so extended roots,
  # deep children and './' roots all relativize against one canonical form.
  $rootNorm = ConvertTo-LexicalFullPath $Root
  $sep = if ($rootNorm.StartsWith('/', [System.StringComparison]::Ordinal)) { '/' } else { '\' }
  $rootFull = $rootNorm.TrimEnd('\', '/') + $sep
  $pathFull = ConvertTo-LexicalFullPath $Path
  if (-not $pathFull.StartsWith($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Path is outside the Windows runtime staging root: $Path"
  }
  return $pathFull.Substring($rootFull.Length).Replace('\', '/')
}

function Get-Sha256 {
  param([string]$Path)
  # Get-FileHash resolves -LiteralPath through the PowerShell provider, which
  # normalizes the path and fails past MAX_PATH; stream the file directly
  # through the \\?\ device namespace instead (staged node trees exceed it on
  # the self-hosted windows-heavy runners). Same digest, lowercase hex.
  $stream = [System.IO.File]::OpenRead((Get-ExtendedPath $Path))
  $sha256 = [System.Security.Cryptography.SHA256]::Create()
  try {
    return ([System.BitConverter]::ToString($sha256.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
  } finally {
    $stream.Dispose()
    $sha256.Dispose()
  }
}

function Get-VerificationMarkerState {
  param([string]$StageManifestSha256 = "")

  $state = [ordered]@{
    schemaVersion = $verificationSchemaVersion
    sourceCommit = ([string]$lock.source.commit).ToLowerInvariant()
    manifestSha256 = ([string]$lock.manifest.sha256).ToLowerInvariant()
    lockFileSha256 = Get-Sha256 -Path $LockFile
    target = [string]$lock.target
  }
  if (-not [string]::IsNullOrWhiteSpace($StageManifestSha256)) {
    $state["stageManifestSha256"] = $StageManifestSha256.ToLowerInvariant()
  }
  return $state
}

function Get-VerificationMarkerContent {
  param([string]$StageManifestSha256 = "")

  $state = Get-VerificationMarkerState -StageManifestSha256 $StageManifestSha256
  return (($state | ConvertTo-Json -Depth 4) + "`n")
}

function Test-VerificationMarker {
  param(
    [string]$Path,
    [string]$StageManifestSha256 = ""
  )

  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
    return $false
  }
  $actual = [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8)
  return $actual -eq (Get-VerificationMarkerContent -StageManifestSha256 $StageManifestSha256)
}

function Get-GitOutput {
  param([string[]]$Arguments)
  # Windows PowerShell 5.1 converts native stderr into ErrorRecord objects;
  # under the script's Stop default the first benign git progress line would
  # abort the resolver even at exit 0. Only git's exit code may decide
  # success (same guard as Assert-RuntimeTrackedFilesClean below).
  $previousPreference = $ErrorActionPreference
  try {
    $ErrorActionPreference = 'Continue'
    $output = @(& git -C $RuntimeRoot @Arguments 2>&1)
    $code = $LASTEXITCODE
  } finally { $ErrorActionPreference = $previousPreference }
  if ($code -ne 0) {
    throw "Unable to inspect Windows runtime submodule: $($output -join ' ')"
  }
  # stderr lines arrive as ErrorRecord objects; keep them in the throw above
  # but out of the parsed value, where a benign warning line would break the
  # anchored matchers of value callers.
  return (($output | Where-Object { $_ -is [string] }) -join "`n").Trim()
}

function Get-SuperprojectGitlinkCommit {
  $sourcePath = [string]$lock.source.path
  $previousPreference = $ErrorActionPreference
  try {
    $ErrorActionPreference = 'Continue'
    $output = @(& git -C $repoRoot ls-files --stage -- $sourcePath 2>&1)
    $code = $LASTEXITCODE
  } finally { $ErrorActionPreference = $previousPreference }
  if ($code -ne 0) {
    throw "Unable to inspect the main-repository Windows runtime gitlink: $($output -join ' ')"
  }
  $line = (($output | Where-Object { $_ -is [string] }) -join "`n").Trim()
  if ($line -notmatch "^160000 ([0-9a-fA-F]{40}) 0`t") {
    throw "Windows runtime submodule gitlink is missing or unresolved in the main-repository index: $sourcePath"
  }
  return $Matches[1].ToLowerInvariant()
}

function Assert-RuntimeTrackedFilesClean {
  param([string]$Root)
  # Release downloads replace tiny LFS pointers with verified payloads outside
  # Git's smudge process. Compare filtered content rather than cached stat size;
  # check index and worktree separately so staged edits cannot be concealed.
  # Worktree diff excludes payload/**: those materialized binaries are SHA-256
  # locked by manifest verification, and running git-lfs clean over them here
  # copies ~152 MiB into .git/lfs/objects on every cache resolve. Non-payload
  # tracked files still run through the configured clean filter and fail closed.
  foreach ($arguments in @(@('diff', '--cached', '--quiet', 'HEAD', '--'), @('diff', '--quiet', '--', '.', ':(exclude)payload/**'))) {
    $previousPreference = $ErrorActionPreference
    try {
      $ErrorActionPreference = 'Continue'
      $diagnostic = @(& git -C $Root @arguments 2>&1)
      $code = $LASTEXITCODE
    } finally { $ErrorActionPreference = $previousPreference }
    # git diff --quiet exits 1 when content differs even with benign stderr
    # warnings; only other exit codes (including negative crash codes) mean
    # inspection itself failed. Do not print filter stderr (may carry URLs).
    if ($code -ne 0 -and $code -ne 1) {
      throw 'Unable to inspect Windows runtime tracked content. Verify required Git filters, including git-lfs, then retry; do not update the lock to bypass an inspection failure.'
    }
    if ($code -eq 1) {
      throw 'Windows runtime tracked content differs from HEAD. Verify required Git filters (including git-lfs) before committing intended changes and updating the main-repository lock.'
    }
  }
}

function Assert-RuntimeIdentity {
  $actualCommit = Get-GitOutput -Arguments @("rev-parse", "HEAD")
  $expectedCommit = ([string]$lock.source.commit).ToLowerInvariant()
  $gitlinkCommit = Get-SuperprojectGitlinkCommit
  if ($gitlinkCommit -ne $expectedCommit) {
    throw "Windows runtime gitlink does not match the main-repository lock. Expected $expectedCommit, found $gitlinkCommit."
  }
  if ($actualCommit -ne $expectedCommit) {
    throw "Windows runtime submodule commit mismatch. Expected $expectedCommit, found $actualCommit."
  }
  $actualUrl = (Get-GitOutput -Arguments @("remote", "get-url", "origin")).TrimEnd('/')
  $expectedUrl = ([string]$lock.source.url).TrimEnd('/')
  if ($actualUrl -ne $expectedUrl) {
    throw "Windows runtime submodule origin URL mismatch. Expected $expectedUrl, found $actualUrl."
  }
  Assert-RuntimeTrackedFilesClean -Root $RuntimeRoot
  return $actualCommit
}

function Get-RuntimeManifestPath {
  $manifestPath = Join-Path $RuntimeRoot ([string]$lock.manifest.path).Replace('/', '\')
  Assert-ChildPath -Root $RuntimeRoot -Path $manifestPath
  return $manifestPath
}

function Read-CompatibleRuntimeManifest {
  param([string]$ManifestPath)

  $manifestJson = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8
  try {
    $manifest = $manifestJson | ConvertFrom-Json
  } catch {
    throw "Windows runtime manifest could not be parsed ($($_.Exception.Message))."
  }
  if (
    [int]$manifest.schemaVersion -ne 2 -or
    [string]$manifest.target -ne [string]$lock.target -or
    # @($null).Count is 1 in PowerShell, so a bare Count check would let a
    # manifest with stagedFiles missing/null through to a late, expensive
    # failure after full staging; -not covers $null/missing/empty up front.
    -not $manifest.stagedFiles -or
    @($manifest.stagedFiles).Count -eq 0
  ) {
    throw "Windows runtime submodule manifest schema or target is incompatible."
  }
  return $manifest
}

function Test-LfsPointer {
  param([string]$Path)
  $item = Get-Item -LiteralPath $Path
  if ($item.Length -gt 1024) { return $false }
  $firstLine = Get-Content -LiteralPath $Path -TotalCount 1 -ErrorAction SilentlyContinue
  return [string]$firstLine -eq "version https://git-lfs.github.com/spec/v1"
}

function Get-VerifiedManifest {
  if (-not (Test-Path -LiteralPath $RuntimeRoot -PathType Container)) {
    throw "Windows runtime submodule is not initialized: $RuntimeRoot. Run 'npm run runtime:windows:init' from pinvou3-app."
  }

  $actualCommit = Assert-RuntimeIdentity

  $manifestPath = Get-RuntimeManifestPath
  if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    throw "Windows runtime submodule manifest is missing: $manifestPath"
  }
  if ((Get-Sha256 -Path $manifestPath) -ne [string]$lock.manifest.sha256) {
    throw "Windows runtime submodule manifest SHA-256 does not match the main-repository lock."
  }

  $manifest = Read-CompatibleRuntimeManifest -ManifestPath $manifestPath
  foreach ($entry in $manifest.files) {
    $sourcePath = Join-Path $RuntimeRoot ([string]$entry.path).Replace('/', '\')
    Assert-ChildPath -Root $RuntimeRoot -Path $sourcePath
    if (-not (Test-Path -LiteralPath $sourcePath -PathType Leaf)) {
      throw "Locked Windows runtime file is missing: $($entry.path)"
    }
    if (Test-LfsPointer -Path $sourcePath) {
      throw "Runtime payload is not materialized: $($entry.path). Run 'npm run runtime:windows:init' to download the pinned Release assets."
    }
    $item = Get-Item -LiteralPath $sourcePath
    if ([long]$item.Length -ne [long]$entry.bytes) {
      throw "Locked Windows runtime file size mismatch: $($entry.path)"
    }
    if ((Get-Sha256 -Path $sourcePath) -ne [string]$entry.sha256) {
      throw "Locked Windows runtime file SHA-256 mismatch: $($entry.path)"
    }
  }

  $vcEntries = @($manifest.files | Where-Object { [string]$_.component -eq "vc_redist" })
  if ($vcEntries.Count -ne 1) {
    throw "Windows runtime manifest must contain exactly one VC++ redistributable."
  }
  $vcSourcePath = Join-Path $RuntimeRoot ([string]$vcEntries[0].path).Replace('/', '\')
  $vcVersionInfo = [System.Diagnostics.FileVersionInfo]::GetVersionInfo($vcSourcePath)
  $vcActualVersion = [System.Version]::new(
    $vcVersionInfo.FileMajorPart,
    $vcVersionInfo.FileMinorPart,
    $vcVersionInfo.FileBuildPart,
    $vcVersionInfo.FilePrivatePart
  )
  if ($vcActualVersion -lt $vcMinimumVersion) {
    throw "Locked VC++ redistributable version $vcActualVersion is older than required version $vcMinimumVersion."
  }

  Write-Host ("Validated Windows runtime submodule: {0} files at {1}" -f $manifest.files.Count, $actualCommit)
  return $manifest
}

function Get-VerifiedOnnxManifest {
  if (-not (Test-Path -LiteralPath $RuntimeRoot -PathType Container)) {
    throw "Windows runtime submodule is not initialized: $RuntimeRoot. Run 'npm run runtime:windows:init:onnx' from pinvou3-app."
  }
  $actualCommit = Assert-RuntimeIdentity
  $manifestPath = Get-RuntimeManifestPath
  if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    throw "Windows runtime submodule manifest is missing: $manifestPath"
  }
  if ((Get-Sha256 -Path $manifestPath) -ne [string]$lock.manifest.sha256) {
    throw "Windows runtime submodule manifest SHA-256 does not match the main-repository lock."
  }
  $manifest = Read-CompatibleRuntimeManifest -ManifestPath $manifestPath
  # ONNX Runtime archive selector (path glob). Keep in sync with
  # release-assets.ps1's -OnnxOnly selector, which instead requires exactly
  # one entry whose component tag equals "onnxruntime"; a manifest satisfying
  # only one selector passes init and fails staging with a confusing error.
  $entries = @($manifest.files | Where-Object { [string]$_.path -like "*/onnxruntime-win-x64-*-runtime.zip" })
  if ($entries.Count -ne 1) {
    throw "Windows runtime manifest must contain exactly one ONNX Runtime archive."
  }
  $sourcePath = Join-Path $RuntimeRoot ([string]$entries[0].path).Replace('/', '\')
  Assert-ChildPath -Root $RuntimeRoot -Path $sourcePath
  if (-not (Test-Path -LiteralPath $sourcePath -PathType Leaf) -or (Test-LfsPointer -Path $sourcePath)) {
    throw "Locked ONNX Runtime archive is unavailable: $sourcePath. Run 'npm run runtime:windows:init:onnx'."
  }
  $item = Get-Item -LiteralPath $sourcePath
  if ([long]$item.Length -ne [long]$entries[0].bytes -or (Get-Sha256 -Path $sourcePath) -ne [string]$entries[0].sha256) {
    throw "Locked ONNX Runtime archive failed verification: $sourcePath"
  }
  Write-Host ("Validated Windows ONNX Runtime at {0}" -f $actualCommit)
  return $manifest
}

function Get-CachedVerifiedManifest {
  param([switch]$VerifyContent)

  # The source marker is only written after a full Get-VerifiedManifest pass
  # (including the VC++ version check) and binds the lock file SHA-256, so a
  # changed lock invalidates it. Identity failures below stay fatal; per-file
  # mismatches just fall back to full verification.
  if (-not (Test-VerificationMarker -Path $sourceVerificationMarkerPath)) {
    return $null
  }

  # A vanished checkout would surface as a raw git error from the identity
  # check below; decline the cache so the full path raises the actionable
  # "not initialized" message instead.
  if (-not (Test-Path -LiteralPath $RuntimeRoot -PathType Container)) {
    return $null
  }

  $actualCommit = Assert-RuntimeIdentity
  $manifestPath = Get-RuntimeManifestPath
  if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
    return $null
  }
  if ((Get-Sha256 -Path $manifestPath) -ne [string]$lock.manifest.sha256) {
    return $null
  }

  $manifest = Read-CompatibleRuntimeManifest -ManifestPath $manifestPath
  foreach ($entry in $manifest.files) {
    $sourcePath = Join-Path $RuntimeRoot ([string]$entry.path).Replace('/', '\')
    Assert-ChildPath -Root $RuntimeRoot -Path $sourcePath
    if (-not (Test-Path -LiteralPath $sourcePath -PathType Leaf)) {
      return $null
    }
    if (Test-LfsPointer -Path $sourcePath) {
      return $null
    }
    if ([long](Get-Item -LiteralPath $sourcePath).Length -ne [long]$entry.bytes) {
      return $null
    }
    if ($VerifyContent -and (Get-Sha256 -Path $sourcePath) -ne [string]$entry.sha256) {
      return $null
    }
  }

  if ($VerifyContent) {
    Write-Host ("Revalidated cached Windows runtime content: {0} files at {1}" -f $manifest.files.Count, $actualCommit)
  } else {
    Write-Host ("Reused Windows runtime verification metadata: {0} files at {1}" -f $manifest.files.Count, $actualCommit)
  }
  return $manifest
}

function Get-StagedRelativePaths {
  param([string]$Root)

  # Normalize $Root once to canonical plain form (no \\?\, dot-folded) and pass
  # that same plain root to enumeration and relativization: enumerated plain
  # children and root then always share one namespace. Existence/container
  # check lives inside Get-LongPathFiles via .NET on the extended root, never
  # Test-Path on raw $Root (PS 5.1 provider mangles \\?\ roots to UNC server '?').
  $plainRoot = ConvertTo-LexicalFullPath $Root
  $metadataPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  [void]$metadataPaths.Add(".verified-lock")
  [void]$metadataPaths.Add(".stage-manifest.json")
  # Walk through the \\?\ namespace: Get-ChildItem -Recurse plus per-file
  # GetFullPath both normalize and throw past MAX_PATH on the staged node
  # tree (self-hosted windows-heavy runner roots push npm's bundled tree to
  # ~263 chars). Relativize with Get-RelativeStagePath (lexical normalization
  # plus boundary-separator check) rather than slicing a raw root string's
  # length: for an already-extended root or a './' root that length mismatches
  # the walked plain paths.
  return @(
    Get-LongPathFiles -Root $plainRoot |
      ForEach-Object {
        $relativePath = Get-RelativeStagePath -Root $plainRoot -Path $_
        if (-not $metadataPaths.Contains($relativePath)) {
          $relativePath
        }
      } |
      Sort-Object
  )
}

function Get-StagedRelativeFiles {
  param([string]$Root)

  $plainRoot = ConvertTo-LexicalFullPath $Root
  $rootSep = if ($plainRoot.StartsWith('/', [System.StringComparison]::Ordinal)) { '/' } else { '\' }
  $rootPrefix = $plainRoot.TrimEnd('\', '/') + $rootSep
  return @(
    Get-StagedRelativePaths -Root $plainRoot | ForEach-Object {
      $relativePath = [string]$_
      $fullPath = $rootPrefix + $relativePath.Replace('/', $rootSep)
      # FileInfo through the \\?\ namespace: Get-Item normalizes and throws
      # past MAX_PATH (deep node tree on self-hosted runners).
      $item = [System.IO.FileInfo]::new((Get-ExtendedPath $fullPath))
      [pscustomobject]@{
        path = $relativePath
        bytes = [long]$item.Length
        sha256 = Get-Sha256 -Path $fullPath
      }
    }
  )
}

function Test-StagedFilesAgainstTrustedManifest {
  param(
    [string]$Root,
    $TrustedEntries
  )

  try {
    $entries = @($TrustedEntries)
    if ($entries.Count -eq 0) {
      return $false
    }
    $plainRoot = ConvertTo-LexicalFullPath $Root
    $rootSep = if ($plainRoot.StartsWith('/', [System.StringComparison]::Ordinal)) { '/' } else { '\' }
    $plainRootPrefix = $plainRoot.TrimEnd('\', '/') + $rootSep

    $expectedByPath = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::OrdinalIgnoreCase)
    # Entries verified below are handed back so the caller can build the
    # stage manifest from them without a second full hash pass of the tree.
    # Accumulate in a List: `+=` on object[] reallocates and copies the whole
    # array on every file (quadratic on staged trees with tens of thousands
    # of files), and the reuse path pays that for a result it discards.
    $verifiedEntries = [System.Collections.Generic.List[object]]::new()
    foreach ($entry in $entries) {
      $relativePath = ([string]$entry.path).Replace('\', '/')
      $sha256 = ([string]$entry.sha256).ToLowerInvariant()
      if (
        [string]::IsNullOrWhiteSpace($relativePath) -or
        $relativePath.StartsWith('/') -or
        $relativePath -match '^[A-Za-z]:' -or
        $relativePath -match '(^|/)\.\.(/|$)' -or
        $relativePath -in @(".verified-lock", ".stage-manifest.json") -or
        $sha256 -notmatch '^[0-9a-f]{64}$' -or
        [long]$entry.bytes -lt 0 -or
        $expectedByPath.ContainsKey($relativePath)
      ) {
        return $false
      }

      $fullPath = $plainRootPrefix + $relativePath.Replace('/', $rootSep)
      Assert-ChildPath -Root $Root -Path $fullPath
      # Existence/size checks through the \\?\ namespace: Test-Path and
      # Get-Item normalize their input and throw past MAX_PATH (deep staged
      # node tree on self-hosted runners); the .NET device-path forms skip
      # normalization instead.
      $extendedPath = Get-ExtendedPath $fullPath
      if (
        -not [System.IO.File]::Exists($extendedPath) -or
        [long]([System.IO.FileInfo]::new($extendedPath)).Length -ne [long]$entry.bytes
      ) {
        return $false
      }
      $actualSha256 = Get-Sha256 -Path $fullPath
      if ($actualSha256 -ne $sha256) {
        return $false
      }
      $expectedByPath.Add($relativePath, $entry)
      $verifiedEntries.Add([pscustomobject]@{
        path = $relativePath
        bytes = [long]$entry.bytes
        sha256 = $sha256
      })
    }

    $actualPaths = @(Get-StagedRelativePaths -Root $Root)
    if ($actualPaths.Count -ne $expectedByPath.Count) {
      return $false
    }
    foreach ($actualPath in $actualPaths) {
      if (-not $expectedByPath.ContainsKey($actualPath)) {
        return $false
      }
    }
    # Success: non-empty (the entries.Count guard above rejects empty sets),
    # so callers may keep using the result as a boolean.
    return $verifiedEntries
  } catch {
    return $false
  }
}

function Get-StageManifestContent {
  param([string]$Root, [object[]]$KnownFiles = @())

  $identity = Get-VerificationMarkerState
  # On the fresh-stage path the caller passes the entries the trusted-manifest
  # verification just hashed, so building the manifest needs no second full
  # hash pass; other callers enumerate and hash the tree here. @() around the
  # if keeps the value an array: an if-statement assignment unrolls a
  # single-element branch into a scalar (and an empty one into $null), which
  # would serialize "files" as a non-array and break the reuse checks.
  $files = @(if (@($KnownFiles).Count -gt 0) { @($KnownFiles) } else { @(Get-StagedRelativeFiles -Root $Root) })
  $manifest = [ordered]@{
    schemaVersion = $stageManifestSchemaVersion
    sourceCommit = $identity.sourceCommit
    manifestSha256 = $identity.manifestSha256
    lockFileSha256 = $identity.lockFileSha256
    target = $identity.target
    files = $files
  }
  $json = $null
  try {
    $json = $manifest | ConvertTo-Json -Depth 6
  } catch {
    throw "Stage manifest could not be serialized ($($_.Exception.Message))."
  }
  return ($json + "`n")
}

function Write-StageManifest {
  param([string]$Root, [object[]]$KnownFiles = @())

  $path = Join-Path $Root ".stage-manifest.json"
  Write-Utf8WithoutBom -Path $path -Content (Get-StageManifestContent -Root $Root -KnownFiles $KnownFiles)
  return $path
}

function Test-StageManifest {
  param(
    [string]$ManifestPath,
    $TrustedEntries
  )

  try {
    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
      return $false
    }
    $cached = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $identity = Get-VerificationMarkerState
    if (
      [int]$cached.schemaVersion -ne $stageManifestSchemaVersion -or
      [string]$cached.sourceCommit -ne [string]$identity.sourceCommit -or
      [string]$cached.manifestSha256 -ne [string]$identity.manifestSha256 -or
      [string]$cached.lockFileSha256 -ne [string]$identity.lockFileSha256 -or
      [string]$cached.target -ne [string]$identity.target
    ) {
      return $false
    }

    # Both vocabularies are normalized to forward slashes before they become
    # dictionary keys: the trusted snapshot is written with forward slashes
    # (Test-StagedFilesAgainstTrustedManifest), so a raw backslash key here
    # would decline reuse forever instead of matching it.
    $trustedByPath = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in @($TrustedEntries)) {
      $relativePath = ([string]$entry.path).Replace('\', '/')
      if ([string]::IsNullOrWhiteSpace($relativePath) -or $trustedByPath.ContainsKey($relativePath)) {
        return $false
      }
      $trustedByPath.Add($relativePath, $entry)
    }

    $cachedByPath = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in @($cached.files)) {
      $relativePath = ([string]$entry.path).Replace('\', '/')
      if (
        [string]::IsNullOrWhiteSpace($relativePath) -or
        $cachedByPath.ContainsKey($relativePath) -or
        -not $trustedByPath.ContainsKey($relativePath)
      ) {
        return $false
      }
      $trusted = $trustedByPath[$relativePath]
      if (
        [long]$entry.bytes -ne [long]$trusted.bytes -or
        ([string]$entry.sha256).ToLowerInvariant() -ne ([string]$trusted.sha256).ToLowerInvariant()
      ) {
        return $false
      }
      $cachedByPath.Add($relativePath, $entry)
    }
    return $cachedByPath.Count -eq $trustedByPath.Count
  } catch {
    return $false
  }
}

function Find-ComponentArchive {
  param([string]$PayloadRoot, [string]$Pattern, [string]$Label)
  $matches = @(Get-ChildItem -LiteralPath $PayloadRoot -File -Filter $Pattern)
  if ($matches.Count -ne 1) {
    throw "Expected exactly one $Label component archive matching '$Pattern', found $($matches.Count)."
  }
  return $matches[0].FullName
}

function Expand-FlattenedRuntime {
  param(
    [string]$ZipPath,
    [string]$Destination,
    [string]$RequiredFile,
    [switch]$OnnxOnly
  )
  # Claim record for the extraction root this call creates. The finally
  # cleanup below degrades to a warning when it fails, so tests (and any
  # future caller) claim leftover trees by this record instead of diffing
  # names in shared TEMP -- a name diff can swallow a concurrent run's active
  # extraction tree. Initialized here (rather than at the top level) so the
  # value exists in every mode, including -ImportFunctionsOnly imports: the
  # import-only early-return is the script's last statement, so the top-level
  # statements above still run, but nothing top-level assigns this variable.
  if (-not (Get-Variable -Name RuntimeExpandCleanupFailures -Scope Script -ErrorAction SilentlyContinue)) {
    $script:RuntimeExpandCleanupFailures = @()
  }
  $temporary = Join-Path ([System.IO.Path]::GetTempPath()) ("pinvou3-runtime-expand-" + [System.Guid]::NewGuid().ToString("N"))
  try {
    Expand-ZipArchiveLongPath -ZipPath $ZipPath -Destination $temporary
    $requiredPath = Get-LongPathFiles -Root $temporary |
      Where-Object { [System.IO.Path]::GetFileName($_) -eq $RequiredFile } |
      Select-Object -First 1
    if ($null -eq $requiredPath) {
      throw "Runtime archive does not contain ${RequiredFile}: $ZipPath"
    }
    New-Item -ItemType Directory -Path $Destination -Force | Out-Null
    if ($OnnxOnly) {
      Copy-Item -LiteralPath $requiredPath -Destination $Destination -Force
      $shared = Join-Path ([System.IO.Path]::GetDirectoryName($requiredPath)) "onnxruntime_providers_shared.dll"
      if (Test-Path -LiteralPath $shared -PathType Leaf) {
        Copy-Item -LiteralPath $shared -Destination $Destination -Force
      }
    } else {
      # Copy-Item -Recurse (and every PS 5.1 provider cmdlet) enforces the
      # 260-char MAX_PATH limit: the node component ships npm's full bundled
      # node_modules, whose deepest files exceed 260 chars under the
      # self-hosted windows-heavy workspace roots. robocopy is long-path
      # native; /E copies the whole subtree including hidden entries, and
      # without /MIR it only adds (the destination was just created). /R:3 /W:2
      # bounds locked-file retries instead of hanging on robocopy's 1M default;
      # /XJ skips junctions. Trailing separators are stripped so a closing
      # quote on a native argument never sees a PS 5.1 \" escape.
      $requiredDirectory = [System.IO.Path]::GetDirectoryName($requiredPath).TrimEnd('\', '/')
      $robocopyDestination = $Destination.TrimEnd('\', '/')
      # Reset LASTEXITCODE first so a failed launch cannot inherit an earlier
      # process's 0; reject negative STATUS/crash codes as well as >=8.
      $global:LASTEXITCODE = 0
      $robocopyOutput = & robocopy $requiredDirectory $robocopyDestination /E /R:3 /W:2 /XJ /NFL /NDL /NJH /NJS /NP
      $robocopyExitCode = $LASTEXITCODE
      if ($robocopyExitCode -lt 0 -or $robocopyExitCode -ge 8) {
        $robocopyTail = (@($robocopyOutput) | Select-Object -Last 5) -join ' | '
        throw ("Robocopy failed with exit code {0} while copying '{1}' to '{2}' (tail: {3})" -f $robocopyExitCode, $requiredDirectory, $Destination, $robocopyTail)
      }
      # Robocopy /E exits 0-7 on success (1 = files copied, 3 = copied plus
      # extraneous destination entries); wrapper scripts forward $LASTEXITCODE
      # as their process exit code, so clear it at the success boundary.
      $global:LASTEXITCODE = 0
    }
  } finally {
    # A throw here would replace the in-flight extraction/copy exception and
    # hide the root cause from the operator, so cleanup failures degrade to a
    # loud warning (the same policy the staging finally blocks below use).
    try {
      Remove-TreeLongPath -Path $temporary -MissingOk
    } catch {
      $script:RuntimeExpandCleanupFailures = @($script:RuntimeExpandCleanupFailures) + @{ Path = $temporary; Error = $_.Exception.Message }
      Write-Warning ("Windows runtime expansion cleanup left a partial tree behind: {0} ({1})" -f $temporary, $_.Exception.Message)
    }
  }
}

function Expand-ComponentRuntime {
  param(
    [string]$ZipPath,
    [string]$Destination,
    [string]$RequiredFile
  )
  New-Item -ItemType Directory -Path $Destination -Force | Out-Null
  Expand-ZipArchiveLongPath -ZipPath $ZipPath -Destination $Destination
  $requiredPath = Join-Path $Destination $RequiredFile
  if (-not (Test-Path -LiteralPath $requiredPath -PathType Leaf)) {
    throw "Component archive is missing required runtime file '${RequiredFile}': $ZipPath"
  }
}

function Test-ManagedArchiveExpansion {
  param(
    $Manifest,
    [string]$ArchiveManifestPath,
    [string]$Destination
  )
  $archiveLocks = @($Manifest.managedArchives | Where-Object { [string]$_.archive -eq $ArchiveManifestPath })
  if ($archiveLocks.Count -ne 1) {
    throw "Managed component archive lock is missing or duplicated: $ArchiveManifestPath"
  }
  $archiveLock = $archiveLocks[0]
  # Same long-path rules as the staged walk: count through the \\?\ namespace
  # walk and verify each entry through the extended .NET forms, so a future
  # archive that deepens its layout cannot reintroduce a MAX_PATH failure.
  $actualFiles = @(Get-LongPathFiles -Root $Destination)
  if ($actualFiles.Count -ne [int]$archiveLock.files) {
    throw "Managed component archive file count mismatch after extraction: $ArchiveManifestPath"
  }
  foreach ($entry in $archiveLock.entries) {
    $entryPath = Join-Path $Destination ([string]$entry.path).Replace('/', '\')
    Assert-ChildPath -Root $Destination -Path $entryPath
    $extendedEntryPath = Get-ExtendedPath $entryPath
    if (-not [System.IO.File]::Exists($extendedEntryPath)) {
      throw "Managed component file is missing after extraction: $ArchiveManifestPath -> $($entry.path)"
    }
    $item = [System.IO.FileInfo]::new($extendedEntryPath)
    if ([long]$item.Length -ne [long]$entry.bytes -or (Get-Sha256 -Path $entryPath) -ne [string]$entry.sha256) {
      throw "Managed component file failed verification after extraction: $ArchiveManifestPath -> $($entry.path)"
    }
  }
}

function Get-RuntimeDescriptorContent {
  param($Manifest, [string]$StageId)
  $relativeRoot = "target/windows-runtime/$StageId"
  # Keep this literal in sync with the component selector: Get-VerifiedManifest
  # locates the redistributable by the manifest component tag ("vc_redist")
  # while this descriptor reads it by the staged path. A manifest satisfying
  # one selector but not the other passes staging and then fails here.
  $vcRedistRelativePath = "payload/vc_redist/VC_redist.x64.exe"
  $vcRedistPath = Join-Path $stagingRoot $vcRedistRelativePath.Replace('/', '\')
  if (-not (Test-Path -LiteralPath $vcRedistPath -PathType Leaf)) {
    throw "Staged VC++ runtime is missing while generating the runtime descriptor: $vcRedistPath"
  }
  $descriptor = [ordered]@{
    schemaVersion = 1
    target = [string]$lock.target
    stageId = $StageId
    configPath = "target/windows-runtime/tauri.generated.conf.json"
    nodeExecutable = "$relativeRoot/expanded/node/node.exe"
    npmExecPath = "$relativeRoot/expanded/node/node_modules/npm/bin/npm-cli.js"
    onnxRuntimeDylib = "$relativeRoot/expanded/onnxruntime/onnxruntime.dll"
    vcRedist = [ordered]@{
      source = "$relativeRoot/$vcRedistRelativePath"
      bytes = [long](Get-Item -LiteralPath $vcRedistPath).Length
      sha256 = Get-Sha256 -Path $vcRedistPath
    }
    asrModel = [ordered]@{
      delivery = "download-on-first-use"
      bundled = $false
      filename = "sensevoice-small-q8.gguf"
    }
  }
  return (($descriptor | ConvertTo-Json -Depth 8) + "`n")
}

function Write-RuntimeDescriptor {
  param($Manifest, [string]$StageId)
  Write-Utf8Atomically -Path $runtimeDescriptorPath -Content (Get-RuntimeDescriptorContent -Manifest $Manifest -StageId $StageId)
}

function Get-TauriOverlayContent {
  param([string]$StageId)
  $relativeRoot = "target/windows-runtime/$StageId"
  $resources = [ordered]@{
    "$relativeRoot/expanded/poppler/" = "runtime/poppler"
    "$relativeRoot/expanded/pandoc/" = "runtime/pandoc"
    "$relativeRoot/expanded/tesseract/" = "runtime/tesseract"
    "$relativeRoot/expanded/python/" = "runtime/python"
    "$relativeRoot/expanded/node/" = "runtime/node"
    "$relativeRoot/expanded/onnxruntime/" = "runtime/onnxruntime"
    "$relativeRoot/expanded/asr/README.md" = "runtime/asr/README.md"
    "$relativeRoot/expanded/asr/pinvou-asr.exe" = "runtime/asr/pinvou-asr.exe"
    "$relativeRoot/expanded/asr/llama-funasr-sensevoice.exe" = "runtime/asr/llama-funasr-sensevoice.exe"
    "$relativeRoot/expanded/asr/models/fsmn-vad.gguf" = "runtime/asr/models/fsmn-vad.gguf"
    "$relativeRoot/expanded/7zip/" = "runtime/7zip"
  }
  $config = [ordered]@{ bundle = [ordered]@{ resources = $resources } }
  return (($config | ConvertTo-Json -Depth 8) + "`n")
}

function Get-PythonInterpreterTagVersion {
  param([string]$Tag, [string]$Prefix)

  if ($Tag -cnotmatch "^${Prefix}(?<major>\d)(?<minor>\d+)$") {
    return $null
  }
  return [pscustomobject]@{
    Major = [int]$Matches['major']
    Minor = [int]$Matches['minor']
  }
}

function Test-CompatiblePurePythonTag {
  param([string]$Tag, $TargetVersion)

  if ($Tag -ceq "py$($TargetVersion.Major)") {
    return $true
  }
  $version = Get-PythonInterpreterTagVersion -Tag $Tag -Prefix 'py'
  return $null -ne $version -and
    $version.Major -eq $TargetVersion.Major -and
    $version.Minor -le $TargetVersion.Minor
}

function Test-PythonWheelTarget {
  param([string]$Filename, [string]$Target)

  if ($Target -cnotmatch '^(cp(?<targetDigits>\d+))-(?<targetPlatform>[a-z0-9_]+)$') {
    return $false
  }
  $targetPython = $Matches[1]
  $targetPlatform = $Matches['targetPlatform']
  $targetVersion = Get-PythonInterpreterTagVersion -Tag $targetPython -Prefix 'cp'
  if ($null -eq $targetVersion) {
    return $false
  }
  if ($Filename -cnotmatch '-(?<python>[^-]+)-(?<abi>[^-]+)-(?<platform>[^-]+)\.whl$') {
    return $false
  }
  $pythonTags = @($Matches['python'].Split('.'))
  $abiTags = @($Matches['abi'].Split('.'))
  $platformTags = @($Matches['platform'].Split('.'))
  foreach ($tag in @($pythonTags) + @($abiTags) + @($platformTags)) {
    if ($tag -cnotmatch '^[a-z0-9_]+$') {
      return $false
    }
  }
  foreach ($pythonTag in $pythonTags) {
    foreach ($abiTag in $abiTags) {
      foreach ($platformTag in $platformTags) {
        $purePython = $abiTag -ceq 'none' -and (
          $pythonTag -ceq $targetPython -or
          (Test-CompatiblePurePythonTag -Tag $pythonTag -TargetVersion $targetVersion)
        )
        $exactCpython = $pythonTag -ceq $targetPython -and $abiTag -ceq $targetPython
        $pythonVersion = Get-PythonInterpreterTagVersion -Tag $pythonTag -Prefix 'cp'
        $stableAbi = $abiTag -ceq 'abi3' -and
          $null -ne $pythonVersion -and
          $pythonVersion.Major -eq $targetVersion.Major -and
          ($pythonVersion.Major -gt 3 -or ($pythonVersion.Major -eq 3 -and $pythonVersion.Minor -ge 2)) -and
          $pythonVersion.Minor -le $targetVersion.Minor
        $compatible = if ($platformTag -ceq $targetPlatform) {
          $exactCpython -or $stableAbi -or $purePython
        } elseif ($platformTag -ceq 'any') {
          $purePython
        } else {
          $false
        }
        if ($compatible) {
          return $true
        }
      }
    }
  }
  return $false
}

function Test-PythonDependencyTarget {
  param($Target)

  if (
    $null -eq $Target -or
    $Target.platform -isnot [string] -or
    $Target.python -isnot [string] -or
    $Target.imports -isnot [System.Array] -or
    $Target.wheels -isnot [System.Array] -or
    $Target.platform -cnotmatch '^[a-z0-9]+-[a-z0-9]+$' -or
    $Target.python -cnotmatch '^\d+\.\d+$' -or
    @($Target.imports).Count -eq 0 -or
    @($Target.wheels).Count -eq 0
  ) {
    return $false
  }
  foreach ($import in @($Target.imports)) {
    if ($import -isnot [string] -or $import -cnotmatch '^[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)*$') {
      return $false
    }
  }

  $wheelTarget = $null
  if ($Target.platform -ceq 'windows-x64') {
    $versionDigits = ([string]$Target.python).Replace('.', '')
    $wheelTarget = "cp${versionDigits}-win_amd64"
  }
  foreach ($wheel in @($Target.wheels)) {
    if (
      $null -eq $wheel -or
      $wheel.name -isnot [string] -or
      $wheel.version -isnot [string] -or
      [string]::IsNullOrWhiteSpace([string]$wheel.name) -or
      [string]::IsNullOrWhiteSpace([string]$wheel.version) -or
      $wheel.filename -isnot [string] -or
      $wheel.url -isnot [string] -or
      $wheel.sha256 -isnot [string] -or
      $wheel.sha256 -cnotmatch '^[0-9a-f]{64}$' -or
      $wheel.filename -cnotmatch '^[A-Za-z0-9._+-]+\.whl$'
    ) {
      return $false
    }
    try {
      $uri = [System.Uri]::new($wheel.url)
    } catch {
      return $false
    }
    if (
      $uri.Scheme -cne 'https' -or
      $uri.Host -cne 'files.pythonhosted.org' -or
      [System.Uri]::UnescapeDataString($uri.Segments[-1]) -cne [string]$wheel.filename -or
      ($null -ne $wheelTarget -and -not (Test-PythonWheelTarget -Filename $wheel.filename -Target $wheelTarget))
    ) {
      return $false
    }
  }
  return $true
}

function Test-PythonDependencyTargets {
  param(
    [string]$PythonRoot,
    [scriptblock]$AbiProbe,
    [string]$ManifestRoot = ""
  )

  $pythonExe = Join-Path $PythonRoot "python.exe"
  if ($null -eq $AbiProbe -and -not (Test-Path -LiteralPath $pythonExe -PathType Leaf)) {
    Write-Warning "Python dependency ABI probe could not find python.exe: $pythonExe"
    return $false
  }
  if ([string]::IsNullOrWhiteSpace($ManifestRoot)) {
    $ManifestRoot = Join-Path $appRoot "resources\mcp-servers"
  }
  if (-not (Test-Path -LiteralPath $ManifestRoot -PathType Container)) {
    Write-Warning "Python dependency manifest root does not exist: $ManifestRoot"
    return $false
  }
  $manifestPaths = @(Get-ChildItem -LiteralPath $ManifestRoot -Filter manifest.json -File -Recurse)
  foreach ($manifestItem in $manifestPaths) {
    $manifestPath = $manifestItem.FullName
    $tool = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $pipDependencies = @($tool.pip_dependencies | Where-Object { $null -ne $_ })
    if ($null -eq $tool.python_dependencies) {
      if ($pipDependencies.Count -gt 0) {
        Write-Warning "Python MCP declares pip_dependencies without a python_dependencies lock: $manifestPath"
        return $false
      }
      continue
    }
    $dependencyLock = $tool.python_dependencies
    if (
      [int]$dependencyLock.schema_version -ne 1 -or
      $dependencyLock.targets -isnot [System.Array] -or
      @($dependencyLock.targets).Count -eq 0
    ) {
      Write-Warning "Python MCP dependency lock schema is invalid: $manifestPath"
      return $false
    }
    $seenPlatforms = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::Ordinal)
    foreach ($target in @($dependencyLock.targets)) {
      if (-not (Test-PythonDependencyTarget -Target $target) -or -not $seenPlatforms.Add([string]$target.platform)) {
        Write-Warning "Python MCP dependency target is invalid or duplicated: $manifestPath"
        return $false
      }
    }
    $windowsTargets = @($dependencyLock.targets | Where-Object { [string]$_.platform -ceq 'windows-x64' })
    if ($windowsTargets.Count -ne 1) {
      Write-Warning "Python MCP dependency lock must contain exactly one windows-x64 target: $manifestPath"
      return $false
    }
    $target = $windowsTargets[0]
    $abiMatches = if ($null -ne $AbiProbe) {
      & $AbiProbe $pythonExe $target
    } else {
      $probe = "import platform,sys; expected=(int(sys.argv[1]),int(sys.argv[2])); machine=platform.machine().lower(); ok=sys.version_info[:2]==expected and machine in ('amd64','x86_64'); raise SystemExit(0 if ok else 17)"
      $version = ([string]$target.python).Split('.')
      # Discard probe stdout: pipeline output would join the trailing boolean into
      # an array and make `-not $abiMatches` false even on a non-zero exit code.
      $null = & $pythonExe -I -S -B -c $probe $version[0] $version[1]
      $LASTEXITCODE -eq 0
    }
    if (-not $abiMatches) {
      Write-Warning "Bundled Python ABI does not match MCP dependency target '$($target.python)/$($target.platform)' in $manifestPath"
      return $false
    }
  }
  return $true
}

function Assert-FreshStagePythonDependencies {
  param([string]$PythonRoot, [scriptblock]$PythonDependencyProbe)

  $valid = if ($null -eq $PythonDependencyProbe) {
    Test-PythonDependencyTargets -PythonRoot $PythonRoot
  } else {
    & $PythonDependencyProbe $PythonRoot
  }
  if (-not $valid) {
    throw "Bundled Python ABI is incompatible with the locked Windows MCP dependency wheels."
  }
}

function Write-TauriOverlay {
  param([string]$StageId)
  Write-Utf8Atomically -Path $generatedConfigPath -Content (Get-TauriOverlayContent -StageId $StageId)
}

function Test-VerifiedStageReusable {
  param($Manifest, [scriptblock]$PythonDependencyProbe)

  $stageMarkerPath = Join-Path $stagingRoot ".verified-lock"
  if (-not (Test-Path -LiteralPath $stageManifestPath -PathType Leaf)) {
    return $false
  }
  $stageManifestSha256 = Get-Sha256 -Path $stageManifestPath
  if (-not (Test-VerificationMarker -Path $stageMarkerPath -StageManifestSha256 $stageManifestSha256)) {
    return $false
  }
  if (-not (Test-StagedFilesAgainstTrustedManifest -Root $stagingRoot -TrustedEntries $Manifest.stagedFiles)) {
    return $false
  }
  if (-not (Test-StageManifest -ManifestPath $stageManifestPath -TrustedEntries $Manifest.stagedFiles)) {
    return $false
  }

  $pythonRoot = Join-Path $stagingRoot "expanded\python"
  $pythonDependenciesValid = if ($null -eq $PythonDependencyProbe) {
    Test-PythonDependencyTargets -PythonRoot $pythonRoot
  } else {
    & $PythonDependencyProbe $pythonRoot
  }
  if (-not $pythonDependenciesValid) {
    return $false
  }

  if (-not (Test-Path -LiteralPath $generatedConfigPath -PathType Leaf)) {
    return $false
  }
  $actualOverlay = [System.IO.File]::ReadAllText($generatedConfigPath, [System.Text.Encoding]::UTF8)
  if ($actualOverlay -ne (Get-TauriOverlayContent -StageId $stageId)) {
    return $false
  }

  if (-not (Test-Path -LiteralPath $runtimeDescriptorPath -PathType Leaf)) {
    return $false
  }
  $actualDescriptor = [System.IO.File]::ReadAllText($runtimeDescriptorPath, [System.Text.Encoding]::UTF8)
  if ($actualDescriptor -ne (Get-RuntimeDescriptorContent -Manifest $Manifest -StageId $stageId)) {
    return $false
  }

  return $true
}

function Stage-Submodule {
  param(
    $Manifest,
    [switch]$Rebuild
  )
  $markerPath = Join-Path $stagingRoot ".verified-lock"
  Assert-ChildPath -Root (Join-Path $tauriRoot "target") -Path $stagingRoot

  $markerValid = $false
  if (Test-Path -LiteralPath $stageManifestPath -PathType Leaf) {
    $existingStageManifestSha256 = Get-Sha256 -Path $stageManifestPath
    $markerValid = Test-VerificationMarker -Path $markerPath -StageManifestSha256 $existingStageManifestSha256
  }
  # Stage reuse is decided by Test-VerifiedStageReusable (which runs the full
  # stagedFiles trust-anchor pass) before this function is called with
  # -Rebuild; a marker alone never authorizes reuse of an unverified tree.
  $needsRestage = $Force -or $Rebuild -or (-not $markerValid)
  if ($needsRestage) {
    New-Item -ItemType Directory -Path $stagingParent -Force | Out-Null
    $temporaryRoot = Join-Path $stagingParent (".tmp-" + [System.Guid]::NewGuid().ToString("N"))
    $stageContext = [pscustomobject]@{
      TemporaryRoot = $temporaryRoot
      PayloadRoot = Join-Path $temporaryRoot "payload"
      ExpandedRoot = Join-Path $temporaryRoot "expanded"
    }
    Assert-ChildPath -Root $stagingParent -Path $stageContext.TemporaryRoot
    try {
      foreach ($entry in $Manifest.files) {
        $sourcePath = Join-Path $RuntimeRoot ([string]$entry.path).Replace('/', '\')
        $destinationPath = Join-Path $stageContext.TemporaryRoot ([string]$entry.path).Replace('/', '\')
        Assert-ChildPath -Root $stageContext.TemporaryRoot -Path $destinationPath
        New-Item -ItemType Directory -Path (Split-Path -Parent $destinationPath) -Force | Out-Null
        Copy-Item -LiteralPath $sourcePath -Destination $destinationPath -Force
      }

      $payloadRoot = $stageContext.PayloadRoot
      $expandedRoot = $stageContext.ExpandedRoot
      Expand-ComponentRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "7zip-runtime.zip" -Label "7-Zip") -Destination (Join-Path $expandedRoot "7zip") -RequiredFile "7z.exe"
      Expand-ComponentRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "asr-runtime.zip" -Label "ASR") -Destination (Join-Path $expandedRoot "asr") -RequiredFile "pinvou-asr.exe"
      Expand-ComponentRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "poppler-runtime.zip" -Label "Poppler") -Destination (Join-Path $expandedRoot "poppler") -RequiredFile "pdftotext.exe"
      Expand-ComponentRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "tesseract-runtime.zip" -Label "Tesseract") -Destination (Join-Path $expandedRoot "tesseract") -RequiredFile "tesseract.exe"
      Test-ManagedArchiveExpansion -Manifest $Manifest -ArchiveManifestPath "payload/7zip-runtime.zip" -Destination (Join-Path $expandedRoot "7zip")
      Test-ManagedArchiveExpansion -Manifest $Manifest -ArchiveManifestPath "payload/asr-runtime.zip" -Destination (Join-Path $expandedRoot "asr")
      Test-ManagedArchiveExpansion -Manifest $Manifest -ArchiveManifestPath "payload/poppler-runtime.zip" -Destination (Join-Path $expandedRoot "poppler")
      Test-ManagedArchiveExpansion -Manifest $Manifest -ArchiveManifestPath "payload/tesseract-runtime.zip" -Destination (Join-Path $expandedRoot "tesseract")

      # The main ASR model is downloaded and verified on first use. Keep only the
      # engine and the small VAD model in installer staging.
      $bundledAsrModelPath = Join-Path $expandedRoot "asr\models\sensevoice-small-q8.gguf"
      if (Test-Path -LiteralPath $bundledAsrModelPath -PathType Leaf) {
        Remove-Item -LiteralPath $bundledAsrModelPath -Force
      }
      if (Test-Path -LiteralPath $bundledAsrModelPath) {
        throw "Download-on-first-use ASR model remained in Windows runtime staging: $bundledAsrModelPath"
      }

      Expand-FlattenedRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "python-*-embed-amd64.zip" -Label "Python") -Destination (Join-Path $expandedRoot "python") -RequiredFile "pythonw.exe"
      Assert-FreshStagePythonDependencies -PythonRoot (Join-Path $expandedRoot "python")
      Expand-FlattenedRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "node-*-win-x64.zip" -Label "Node.js") -Destination (Join-Path $expandedRoot "node") -RequiredFile "node.exe"
      Expand-FlattenedRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "pandoc-*-windows-x86_64.zip" -Label "Pandoc") -Destination (Join-Path $expandedRoot "pandoc") -RequiredFile "pandoc.exe"
      Expand-FlattenedRuntime -ZipPath (Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "onnxruntime-win-x64-*-runtime.zip" -Label "ONNX Runtime") -Destination (Join-Path $expandedRoot "onnxruntime") -RequiredFile "onnxruntime.dll" -OnnxOnly
      # The trust-anchor verification hashes every staged file; hand its
      # result to the manifest writer so the tree is not hashed a second time.
      $verifiedStagedFiles = Test-StagedFilesAgainstTrustedManifest -Root $temporaryRoot -TrustedEntries $Manifest.stagedFiles
      if (-not $verifiedStagedFiles) {
        throw "Generated Windows runtime staging does not match the locked private-runtime stagedFiles manifest."
      }
      $temporaryStageManifestPath = Write-StageManifest -Root $temporaryRoot -KnownFiles $verifiedStagedFiles
      $temporaryStageManifestSha256 = Get-Sha256 -Path $temporaryStageManifestPath
      Write-Utf8WithoutBom -Path (Join-Path $temporaryRoot ".verified-lock") -Content (Get-VerificationMarkerContent -StageManifestSha256 $temporaryStageManifestSha256)

      if (Test-Path -LiteralPath $stagingRoot) {
        Remove-TreeLongPath -Path $stagingRoot
      }
      Move-Item -LiteralPath $stageContext.TemporaryRoot -Destination $stagingRoot
    } finally {
      try {
        Remove-TreeLongPath -Path $stageContext.TemporaryRoot -MissingOk
      } catch {
        Write-Warning ("Windows runtime staging cleanup left a temporary tree behind: {0} ({1})" -f $stageContext.TemporaryRoot, $_.Exception.Message)
      }
    }
  }

  Write-TauriOverlay -StageId $stageId
  Write-RuntimeDescriptor -Manifest $Manifest -StageId $stageId
  Write-Host ("Staged Windows runtime submodule: {0}" -f $stagingRoot)
  Write-Host ("Generated Tauri overlay: {0}" -f $generatedConfigPath)
  Write-Host ("Generated runtime descriptor: {0}" -f $runtimeDescriptorPath)
}

function Get-OnnxDevDescriptorContent {
  param([string]$StageId, [string]$DylibPath)
  $descriptor = [ordered]@{
    schemaVersion = 1
    target = [string]$lock.target
    stageId = $StageId
    onnxRuntimeDylib = Get-RelativeStagePath -Root $tauriRoot -Path $DylibPath
    bytes = [long](Get-Item -LiteralPath $DylibPath).Length
    sha256 = Get-Sha256 -Path $DylibPath
  }
  return (($descriptor | ConvertTo-Json -Depth 4) + "`n")
}

function Test-OnnxDevStageReusable {
  param([string]$StageRoot)
  if (-not (Test-Path -LiteralPath $onnxDevDescriptorPath -PathType Leaf)) { return $false }
  try {
    $descriptor = Get-Content -LiteralPath $onnxDevDescriptorPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([int]$descriptor.schemaVersion -ne 1 -or [string]$descriptor.stageId -ne $stageId) { return $false }
    $dylib = Join-Path $tauriRoot ([string]$descriptor.onnxRuntimeDylib).Replace('/', '\')
    Assert-ChildPath -Root $tauriRoot -Path $dylib
    $expectedDylib = Join-Path $StageRoot "onnxruntime\onnxruntime.dll"
    if (-not ([System.IO.Path]::GetFullPath($dylib)).Equals([System.IO.Path]::GetFullPath($expectedDylib), [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    if (-not (Test-Path -LiteralPath $dylib -PathType Leaf)) { return $false }
    $item = Get-Item -LiteralPath $dylib
    return [long]$item.Length -eq [long]$descriptor.bytes -and (Get-Sha256 -Path $dylib) -eq [string]$descriptor.sha256
  } catch {
    return $false
  }
}

function Stage-OnnxRuntime {
  param($Manifest)
  $onnxStageRoot = Join-Path $stagingParent ($stageId + "-onnx-dev")
  if (-not $Force -and (Test-OnnxDevStageReusable -StageRoot $onnxStageRoot)) {
    Write-Host ("Reused verified Windows ONNX Runtime staging: {0}" -f $onnxStageRoot)
    return
  }
  $temporaryRoot = Join-Path $stagingParent (".onnx-tmp-" + [System.Guid]::NewGuid().ToString("N"))
  Assert-ChildPath -Root $stagingParent -Path $temporaryRoot
  try {
    $payloadRoot = Join-Path $RuntimeRoot "payload"
    $destination = Join-Path $temporaryRoot "onnxruntime"
    $archive = Find-ComponentArchive -PayloadRoot $payloadRoot -Pattern "onnxruntime-win-x64-*-runtime.zip" -Label "ONNX Runtime"
    Expand-FlattenedRuntime -ZipPath $archive -Destination $destination -RequiredFile "onnxruntime.dll" -OnnxOnly
    $dylib = Join-Path $destination "onnxruntime.dll"
    if (-not (Test-Path -LiteralPath $dylib -PathType Leaf)) {
      throw "ONNX Runtime staging did not produce onnxruntime.dll"
    }
    if (Test-Path -LiteralPath $onnxStageRoot) {
      Remove-TreeLongPath -Path $onnxStageRoot
    }
    Move-Item -LiteralPath $temporaryRoot -Destination $onnxStageRoot
    $finalDylib = Join-Path $onnxStageRoot "onnxruntime\onnxruntime.dll"
    Write-Utf8Atomically -Path $onnxDevDescriptorPath -Content (Get-OnnxDevDescriptorContent -StageId $stageId -DylibPath $finalDylib)
  } finally {
    try {
      Remove-TreeLongPath -Path $temporaryRoot -MissingOk
    } catch {
      Write-Warning ("Windows ONNX staging cleanup left a temporary tree behind: {0} ({1})" -f $temporaryRoot, $_.Exception.Message)
    }
  }
  Write-Host ("Staged Windows ONNX Runtime for development: {0}" -f $onnxStageRoot)
  Write-Host ("Generated ONNX development descriptor: {0}" -f $onnxDevDescriptorPath)
}

function Enter-ResolverLock {
  param([int]$TimeoutSeconds = 120)

  New-Item -ItemType Directory -Path $stagingParent -Force | Out-Null
  $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
  while ($true) {
    try {
      return [System.IO.File]::Open(
        $resolverLockPath,
        [System.IO.FileMode]::OpenOrCreate,
        [System.IO.FileAccess]::ReadWrite,
        [System.IO.FileShare]::None
      )
    } catch [System.IO.IOException] {
      if ([DateTime]::UtcNow -ge $deadline) {
        throw "Timed out waiting for the Windows runtime resolver lock: $resolverLockPath"
      }
      Start-Sleep -Milliseconds 200
    }
  }
}

function Invoke-RuntimeResolution {
  if ($Mode -eq "StageOnnx") {
    Stage-OnnxRuntime -Manifest (Get-VerifiedOnnxManifest)
    return
  }
  $verifiedManifest = $null
  $sourceMetadataWasCached = $false
  if (-not $Force) {
    $verifiedManifest = Get-CachedVerifiedManifest -VerifyContent:($Mode -eq "Validate")
    $sourceMetadataWasCached = $null -ne $verifiedManifest
  }

  if ($null -eq $verifiedManifest) {
    $verifiedManifest = Get-VerifiedManifest
    Write-Utf8Atomically -Path $sourceVerificationMarkerPath -Content (Get-VerificationMarkerContent)
  }

  if ($Mode -ne "Stage") {
    return
  }

  if (-not $Force -and (Test-VerifiedStageReusable -Manifest $verifiedManifest)) {
    Write-Host ("Reused verified Windows runtime staging: {0}" -f $stagingRoot)
    Write-Host ("Reused Tauri overlay: {0}" -f $generatedConfigPath)
    Write-Host ("Reused runtime descriptor: {0}" -f $runtimeDescriptorPath)
    return
  }

  if ($sourceMetadataWasCached) {
    Write-Host "Cached staging failed integrity checks; revalidating source payloads before rebuilding."
    $verifiedManifest = Get-VerifiedManifest
    Write-Utf8Atomically -Path $sourceVerificationMarkerPath -Content (Get-VerificationMarkerContent)
  }

  Stage-Submodule -Manifest $verifiedManifest -Rebuild
}

if ($ImportFunctionsOnly) {
  return
}

$resolverLock = Enter-ResolverLock
try {
  Invoke-RuntimeResolution
} finally {
  if ($null -ne $resolverLock) {
    $resolverLock.Dispose()
  }
}
