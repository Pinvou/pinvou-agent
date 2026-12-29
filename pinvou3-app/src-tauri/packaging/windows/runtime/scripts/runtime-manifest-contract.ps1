$ErrorActionPreference = "Stop"

# A Windows PowerShell 5.1 process spawned under a pwsh 7 parent (a CI step
# shell or a pwsh terminal) inherits pwsh's PSModulePath and then cannot load
# its own built-in modules: Get-FileHash raises CommandNotFound and Get-Acl
# resolves the unloadable PowerShell 7 module. Rebuild the host default
# module path whenever the process path is missing the system module
# directory or carries pwsh entries; plain 5.1 consoles and the NSIS install
# context already match and are left untouched.
if ($PSVersionTable.PSVersion.Major -lt 6) {
  $systemModulePath = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\Modules"
  $modulePathEntries = @(
    [System.Environment]::GetEnvironmentVariable("PSModulePath", "Process") -split ";"
  ) | Where-Object { $_ }
  $pwshModuleEntries = $modulePathEntries | Where-Object {
    $_ -like "*\PowerShell\7\Modules" -or $_ -like "*\PowerShell\Modules"
  }
  if (($modulePathEntries -notcontains $systemModulePath) -or $pwshModuleEntries) {
    $env:PSModulePath = @(
      (Join-Path $HOME "Documents\WindowsPowerShell\Modules"),
      (Join-Path $env:ProgramFiles "WindowsPowerShell\Modules"),
      $systemModulePath
    ) -join ";"
  }
}

function Get-CanonicalWindowsRuntimeManifestPath {
  param([string]$Path)

  if (
    [string]::IsNullOrWhiteSpace($Path) -or
    $Path.StartsWith('/') -or
    $Path.StartsWith('\') -or
    $Path -match '^[A-Za-z]:' -or
    $Path.Contains('\')
  ) {
    throw "Windows runtime manifest path must be a canonical relative path: $Path"
  }

  $segments = @($Path.Split('/'))
  foreach ($segment in $segments) {
    if (
      [string]::IsNullOrEmpty($segment) -or
      $segment -eq '.' -or
      $segment -eq '..' -or
      $segment -ne $segment.Trim() -or
      $segment.EndsWith('.') -or
      $segment.Contains(':')
    ) {
      throw "Windows runtime manifest path contains a non-canonical segment: $Path"
    }
  }

  return $Path.Normalize([System.Text.NormalizationForm]::FormC)
}

function Get-WindowsRuntimeRelativePath {
  param([string]$Root, [string]$Path)

  $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd([char[]]@('\', '/')) + '\'
  $pathFull = [System.IO.Path]::GetFullPath($Path)
  if (-not $pathFull.StartsWith($rootFull, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Windows runtime staged file is outside the selected lifecycle root: $Path"
  }
  return Get-CanonicalWindowsRuntimeManifestPath -Path $pathFull.Substring($rootFull.Length).Replace('\', '/')
}

function Assert-WindowsRuntimeStagedFilesDeclared {
  param($Manifest)

  if ([int]$Manifest.schemaVersion -lt 2) {
    return
  }
  if ($null -eq $Manifest.stagedFiles -or @($Manifest.stagedFiles).Count -eq 0) {
    throw "Windows runtime manifest schema 2 must contain stagedFiles."
  }
}

function Assert-WindowsRuntimeStagedFilesExact {
  param($Manifest, [string]$StageRoot)

  if ([int]$Manifest.schemaVersion -lt 2) {
    return
  }
  Assert-WindowsRuntimeStagedFilesDeclared -Manifest $Manifest
  if (-not (Test-Path -LiteralPath $StageRoot -PathType Container)) {
    throw "Windows runtime stagedFiles lifecycle root is missing: $StageRoot"
  }

  $entries = @($Manifest.stagedFiles)

  $expected = [System.Collections.Generic.Dictionary[string, object]]::new([System.StringComparer]::OrdinalIgnoreCase)
  for ($entryIndex = 0; $entryIndex -lt $entries.Count; $entryIndex++) {
    $entry = $entries[$entryIndex]
    # A PSCustomObject missing a metadata property reads as $null. Name the
    # missing fields here so the diagnostic points at the manifest format
    # instead of degrading into a generic per-file verification failure (or,
    # for a missing path, a canonical-path error with an empty path).
    $missingMetadata = @(
      if ($null -eq $entry.path) { "path" }
      if ($null -eq $entry.bytes) { "bytes" }
      if ($null -eq $entry.sha256) { "sha256" }
    )
    if ($missingMetadata.Count -gt 0) {
      throw "Windows runtime stagedFiles entry $entryIndex is missing metadata: $($missingMetadata -join ', ')."
    }
    $canonicalPath = Get-CanonicalWindowsRuntimeManifestPath -Path ([string]$entry.path)
    if ($expected.ContainsKey($canonicalPath)) {
      throw "Windows runtime stagedFiles contains a duplicate canonical path: $canonicalPath"
    }
    $expected.Add($canonicalPath, $entry)
  }

  $actual = [System.Collections.Generic.Dictionary[string, System.IO.FileInfo]]::new([System.StringComparer]::OrdinalIgnoreCase)
  foreach ($file in Get-ChildItem -LiteralPath $StageRoot -File -Recurse -Force) {
    $canonicalPath = Get-WindowsRuntimeRelativePath -Root $StageRoot -Path $file.FullName
    if ($actual.ContainsKey($canonicalPath)) {
      throw "Windows runtime lifecycle contains a duplicate canonical file path: $canonicalPath"
    }
    $actual.Add($canonicalPath, $file)
  }

  foreach ($canonicalPath in $expected.Keys) {
    if (-not $actual.ContainsKey($canonicalPath)) {
      throw "Windows runtime staged file is missing: $canonicalPath"
    }
  }
  foreach ($canonicalPath in $actual.Keys) {
    if (-not $expected.ContainsKey($canonicalPath)) {
      throw "Windows runtime lifecycle contains an extra file: $canonicalPath"
    }
  }

  foreach ($canonicalPath in $expected.Keys) {
    $entry = $expected[$canonicalPath]
    $file = $actual[$canonicalPath]
    $sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    # Name the failed field with both sides: a bare "failed verification"
    # cannot distinguish a size drift from a content drift on a staged tree.
    if ([long]$file.Length -ne [long]$entry.bytes) {
      throw "Windows runtime staged file failed verification (bytes: manifest $($entry.bytes), actual $($file.Length)): $canonicalPath"
    }
    if ($sha256 -ne [string]$entry.sha256) {
      throw "Windows runtime staged file failed verification (sha256: manifest $([string]$entry.sha256), actual $sha256): $canonicalPath"
    }
  }
}
