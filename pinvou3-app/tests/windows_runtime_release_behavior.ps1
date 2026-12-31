$ErrorActionPreference = 'Stop'

# Cross-platform behavioral suite for the Windows runtime Release transport,
# verified-stage reuse gate, and NSIS resource mapping helpers. Runs under both
# Windows PowerShell 5.1 (test:windows-runtime on windows-latest) and pwsh on
# macOS/Linux so semantic regressions are caught without regex source pins.

$appRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$runtimeScripts = Join-Path $appRoot 'src-tauri\packaging\windows\runtime\scripts'
$nsisScripts = Join-Path $appRoot 'src-tauri\packaging\windows\nsis\scripts'
# stage-resources first so resolve-runtime's Assert-ChildPath and
# Write-Utf8WithoutBom remain the active definitions for resolver functions.
. (Join-Path $nsisScripts 'stage-resources.ps1') -ImportFunctionsOnly
. (Join-Path $runtimeScripts 'release-assets.ps1') -ImportFunctionsOnly
. (Join-Path $runtimeScripts 'resolve-runtime.ps1') -ImportFunctionsOnly
# Load the zip helper assemblies before first use: Windows PowerShell 5.1 does
# not preload System.IO.Compression* (pwsh 7 already has them), and the deep
# zip fixture below resolves ZipArchiveMode at runtime instead of via a type
# literal. Add-Type is idempotent; the guard keeps the script usable when an
# assembly is already loaded or its simple name cannot be probed in a
# constrained host - the zip fixture itself asserts a clear failure if the
# enum truly cannot resolve.
foreach ($zipAssemblyName in @('System.IO.Compression', 'System.IO.Compression.FileSystem')) {
  try {
    Add-Type -AssemblyName $zipAssemblyName -ErrorAction Stop | Out-Null
  } catch {
    # Already loaded or unavailable in this host; the zip fixture below
    # reports a clear resolution failure instead of Enum::Parse's
    # "Parameter name: enumType" null error.
  }
}

function Assert-True {
  param([bool]$Condition, [string]$Message)
  if (-not $Condition) {
    throw $Message
  }
}

function Get-IndependentSha256 {
  param([byte[]]$Bytes)
  $sha = [System.Security.Cryptography.SHA256]::Create()
  try {
    return ([System.BitConverter]::ToString($sha.ComputeHash($Bytes))).Replace('-', '').ToLowerInvariant()
  } finally {
    $sha.Dispose()
  }
}

function Get-BaseErrorText {
  param($ErrorRecord)
  $ex = $ErrorRecord.Exception
  if ($null -ne $ex) { return $ex.GetBaseException().Message }
  return [string]$ErrorRecord
}

$script:passedCount = 0
$script:failedCases = [System.Collections.Generic.List[string]]::new()
function Invoke-Case {
  param([string]$Name, [scriptblock]$Body)
  try {
    & $Body
    $script:passedCount++
  } catch {
    $script:failedCases.Add("$Name => $($_.Exception.Message)")
  }
}

$onWindows = ([System.IO.Path]::DirectorySeparatorChar -eq '\')
$fixtureRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('pinvou-release-behavior-' + [Guid]::NewGuid().ToString('N'))
[void][System.IO.Directory]::CreateDirectory($fixtureRoot)

# Install a redirect-loop allowlist seam: only loopback HTTP requests to the
# fixture listener bypass the four-host HTTPS rule; every other host (including
# redirect targets off loopback) runs the real production Assert-RuntimeReleaseUri.
$script:OriginalReleaseAllowlist = (Get-Command Assert-RuntimeReleaseUri -CommandType Function).ScriptBlock
$script:AllowLoopbackFixture = $false
$script:LoopbackFixturePort = 0
function Assert-RuntimeReleaseUri {
  param([Uri]$Uri)
  if ($script:AllowLoopbackFixture -and $Uri.Host -eq '127.0.0.1' -and $Uri.Port -eq $script:LoopbackFixturePort) {
    return
  }
  & $script:OriginalReleaseAllowlist -Uri $Uri
}

$loopbackListener = $null
$loopbackServer = $null
$loopbackState = $null
$savedProxyEnv = @{}

try {
  Invoke-Case 'Assert-RuntimeReleaseUri allowlist table (F1)' {
    foreach ($good in @(
      'https://github.com/org/repo/releases/download/tag/a.zip',
      'https://github.com:443/org/repo/releases/download/tag/a.zip',
      'https://release-assets.githubusercontent.com/asset/1',
      'https://objects.githubusercontent.com/asset/2',
      'https://github-releases.githubusercontent.com/asset/3'
    )) {
      $ok = $false
      try {
        Assert-RuntimeReleaseUri -Uri ([Uri]$good)
        $ok = $true
      } catch { }
      Assert-True $ok "expected allowlisted URI to pass: $good"
    }
    foreach ($bad in @(
      'http://github.com/org/repo/releases/download/tag/a.zip',
      'https://github.com:8443/org/repo/releases/download/tag/a.zip',
      'https://user:pw@github.com/org/repo/a.zip',
      'https://evil.example/a.zip',
      'https://github.com.evil.example/a.zip'
    )) {
      $rejectedByAllowlist = $false
      try {
        Assert-RuntimeReleaseUri -Uri ([Uri]$bad)
      } catch {
        $rejectedByAllowlist = (Get-BaseErrorText $_) -match 'approved GitHub HTTPS endpoint'
      }
      Assert-True $rejectedByAllowlist "expected allowlist rejection for: $bad"
    }
  }

  Invoke-Case 'Test-RuntimeReleaseFile exact size and SHA-256 (F3)' {
    $dir = Join-Path $fixtureRoot 'file-verify'
    [void][System.IO.Directory]::CreateDirectory($dir)
    $file = Join-Path $dir 'asset.bin'
    $original = [System.Text.Encoding]::ASCII.GetBytes('ABCDEFGH')
    [System.IO.File]::WriteAllBytes($file, $original)
    $entry = [pscustomobject]@{ bytes = 8; sha256 = (Get-IndependentSha256 $original) }
    Assert-True (Test-RuntimeReleaseFile -Path $file -Entry $entry) 'exact size+sha must pass'

    [System.IO.File]::WriteAllBytes($file, [System.Text.Encoding]::ASCII.GetBytes('ABCDEFGX'))
    Assert-True (-not (Test-RuntimeReleaseFile -Path $file -Entry $entry)) 'same-size content tamper must fail SHA-256 verification'

    [System.IO.File]::WriteAllBytes($file, $original)
    $wrongSize = [pscustomobject]@{ bytes = 9; sha256 = $entry.sha256 }
    Assert-True (-not (Test-RuntimeReleaseFile -Path $file -Entry $wrongSize)) 'size mismatch must fail even with matching hash'
  }

  # Shared Sync-RuntimeReleaseAssets fixture builder.
  function New-SyncFixture {
    param([string]$Name)
    $dir = Join-Path $fixtureRoot $Name
    [void][System.IO.Directory]::CreateDirectory($dir)
    $commit = 'dcde8f01dc009c4acecfbe3bc64dff39de22d341'
    $lock = [pscustomobject]@{
      source = [pscustomobject]@{ commit = $commit; url = 'https://github.com/Pinvou/pinvou3-windows-runtime.git' }
      manifest = [pscustomobject]@{ path = 'windows-runtime.manifest.json'; sha256 = '' }
    }
    return [pscustomobject]@{
      RuntimeDir = $dir
      CacheDir = (Join-Path $fixtureRoot ($Name + '-cache'))
      Commit = $commit
      Lock = $lock
    }
  }

  function Set-SyncManifest {
    param($Fixture, $Files, [bool]$CorruptLockHash = $false)
    $doc = [ordered]@{ schemaVersion = 2; target = 'windows-x86_64'; files = @($Files) }
    $json = ($doc | ConvertTo-Json -Depth 6)
    $path = Join-Path $Fixture.RuntimeDir 'windows-runtime.manifest.json'
    [System.IO.File]::WriteAllText($path, $json, [System.Text.UTF8Encoding]::new($false))
    $bytes = [System.IO.File]::ReadAllBytes($path)
    $Fixture.Lock.manifest.sha256 = if ($CorruptLockHash) { ('b' * 64) } else { (Get-IndependentSha256 $bytes) }
    if ($CorruptLockHash -and $Fixture.Lock.manifest.sha256 -eq (Get-IndependentSha256 $bytes)) {
      $Fixture.Lock.manifest.sha256 = ('c' * 64)
    }
  }

  function Invoke-SyncRejectedWithoutDownload {
    param([string]$Label, $Fixture)
    $bytes4 = [System.Text.Encoding]::ASCII.GetBytes('data')
    $baseEntry = [pscustomobject]@{ path = 'payload/core.zip'; bytes = 4; sha256 = (Get-IndependentSha256 $bytes4); component = 'core' }
    $files = @($baseEntry)
    switch ($Label) {
      'zero-bytes' { $files[0].bytes = 0 }
      'two-gib' { $files[0].bytes = [long]2147483648 }
      'bad-sha256' { $files[0].sha256 = 'z' * 64 }
      'uppercase-sha256' { $files[0].sha256 = 'A' * 64 }
      'duplicate-names' {
        $second = [pscustomobject]@{ path = 'payload/other/core.zip'; bytes = 4; sha256 = $files[0].sha256; component = 'other' }
        $files = @($files[0], $second)
      }
      'device-con' { $files[0].path = 'payload/CON' }
      'device-com1-ext' { $files[0].path = 'payload/sub/com1.zip' }
      'trailing-dot' { $files[0].path = 'payload/foo./bar.zip' }
      'prefix-collision' {
        $files[0].path = 'payload/foo'
        $second = [pscustomobject]@{ path = 'payload/foo/bar.zip'; bytes = 4; sha256 = $files[0].sha256; component = 'other' }
        $files = @($files[0], $second)
      }
      'manifest-sha-mismatch' { }
    }
    $corruptHash = ($Label -eq 'manifest-sha-mismatch')
    Set-SyncManifest -Fixture $Fixture -Files $files -CorruptLockHash $corruptHash
    $script:syncDownloadCalls = 0
    $downloadMock = { param($Uri, $Destination, $ExpectedBytes) $script:syncDownloadCalls++ }
    $threw = $false
    try {
      Sync-RuntimeReleaseAssets -RuntimeRoot $Fixture.RuntimeDir -CacheRoot $Fixture.CacheDir -Lock $Fixture.Lock -Commit $Fixture.Commit -Download $downloadMock
    } catch {
      $threw = $true
    }
    Assert-True $threw "expected pre-download rejection ($Label) to throw"
    Assert-True ($script:syncDownloadCalls -eq 0) "pre-download validation ($Label) invoked Download $script:syncDownloadCalls times (expected 0)"
  }

  Invoke-Case 'Sync-RuntimeReleaseAssets pre-download validation before any fetch (F4)' {
    $cases = @(
      'zero-bytes',
      'two-gib',
      'bad-sha256',
      'uppercase-sha256',
      'duplicate-names',
      'device-con',
      'device-com1-ext',
      'trailing-dot',
      'prefix-collision',
      'manifest-sha-mismatch'
    )
    $index = 0
    foreach ($caseName in $cases) {
      $fx = New-SyncFixture -Name ('reject-' + $index + '-' + $caseName)
      $index++
      Invoke-SyncRejectedWithoutDownload -Label $caseName -Fixture $fx
    }
    # Reverse-order prefix collision must also fail before any download.
    $fxRev = New-SyncFixture -Name 'reject-rev-prefix'
    $e1 = [pscustomobject]@{ path = 'payload/foo/bar.zip'; bytes = 4; sha256 = ('a' * 64); component = 'a' }
    $e2 = [pscustomobject]@{ path = 'payload/FOO'; bytes = 4; sha256 = ('a' * 64); component = 'b' }
    Set-SyncManifest -Fixture $fxRev -Files @($e1, $e2)
    $script:syncDownloadCalls = 0
    $threwRev = $false
    try {
      Sync-RuntimeReleaseAssets -RuntimeRoot $fxRev.RuntimeDir -CacheRoot $fxRev.CacheDir -Lock $fxRev.Lock -Commit $fxRev.Commit -Download { param($u, $d, $b) $script:syncDownloadCalls++ }
    } catch { $threwRev = $true }
    Assert-True ($threwRev -and $script:syncDownloadCalls -eq 0) 'case-insensitive reverse prefix collision must fail before download'
  }

  Invoke-Case 'Sync-RuntimeReleaseAssets enforces manifest target windows-x86_64 before download' {
    $payloadBytes = [System.Text.Encoding]::ASCII.GetBytes('target-check-payload')
    $entry = [pscustomobject]@{
      path = 'payload/target-check.zip'
      bytes = $payloadBytes.Length
      sha256 = (Get-IndependentSha256 $payloadBytes)
      component = 'core'
    }
    foreach ($badTarget in @('linux-x64', 'windows-arm64', 'WINDOWS-X86_64')) {
      $fx = New-SyncFixture -Name ('bad-target-' + $badTarget)
      $manifestPath = Join-Path $fx.RuntimeDir 'windows-runtime.manifest.json'
      $doc = [ordered]@{ schemaVersion = 2; target = $badTarget; files = @($entry) }
      [System.IO.File]::WriteAllText($manifestPath, ($doc | ConvertTo-Json -Depth 6), [System.Text.UTF8Encoding]::new($false))
      $fx.Lock.manifest.sha256 = Get-IndependentSha256 ([System.IO.File]::ReadAllBytes($manifestPath))

      $script:targetDownloadCalls = 0
      $msg = ''
      try {
        Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $fx.Commit -Download {
          param($Uri, $Destination, $ExpectedBytes)
          $script:targetDownloadCalls++
          [System.IO.File]::WriteAllBytes($Destination, $payloadBytes)
        }
      } catch {
        $msg = Get-BaseErrorText $_
      }
      Assert-True ($msg -ceq 'Unsupported runtime Release manifest.') "target '$badTarget' must fail the target gate with 'Unsupported runtime Release manifest.', got: '$msg'"
      Assert-True ($script:targetDownloadCalls -eq 0) "target '$badTarget' invoked downloader $script:targetDownloadCalls times (expected 0)"
      Assert-True (-not [System.IO.File]::Exists((Get-ReleaseExtendedPath (Join-Path $fx.RuntimeDir $entry.path)))) "target '$badTarget' must not materialize payload"
    }

    # Positive control: identical fixture with the exact target downloads and materializes.
    $fxOk = New-SyncFixture -Name 'target-positive-control'
    Set-SyncManifest -Fixture $fxOk -Files @($entry)
    $script:targetDownloadCalls = 0
    Sync-RuntimeReleaseAssets -RuntimeRoot $fxOk.RuntimeDir -CacheRoot $fxOk.CacheDir -Lock $fxOk.Lock -Commit $fxOk.Commit -Download {
      param($Uri, $Destination, $ExpectedBytes)
      $script:targetDownloadCalls++
      [System.IO.File]::WriteAllBytes($Destination, $payloadBytes)
    }
    Assert-True ($script:targetDownloadCalls -eq 1) 'windows-x86_64 control fixture must download and materialize once'
  }

  Invoke-Case 'Commit format gate requires lowercase 40-hex independent of lock match' {
    $commitBytes = [System.Text.Encoding]::ASCII.GetBytes('commit-format-payload')
    $commitEntry = [pscustomobject]@{
      path = 'payload/commit-check.zip'
      bytes = $commitBytes.Length
      sha256 = (Get-IndependentSha256 $commitBytes)
      component = 'core'
    }
    foreach ($badCommit in @('abc', ('g' * 40), ('A' * 40), ('0' * 39), ('0' * 41))) {
      $fx = New-SyncFixture -Name ('bad-commit-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
      Set-SyncManifest -Fixture $fx -Files @($commitEntry)
      # Lock commit matches the malformed Commit so only the format regex leg
      # (not lock-vs-argument mismatch) can reject it.
      $fx.Lock.source.commit = $badCommit

      $identityMsg = ''
      try {
        Assert-RuntimeReleaseLockIdentity -Lock $fx.Lock -Commit $badCommit | Out-Null
      } catch {
        $identityMsg = Get-BaseErrorText $_
      }
      Assert-True ($identityMsg -ceq 'Runtime Release must be bound to the locked GitHub repository and gitlink.') "Assert-RuntimeReleaseLockIdentity must reject Commit '$badCommit' even when lock matches, got: '$identityMsg'"

      $script:commitDownloadCalls = 0
      $syncMsg = ''
      try {
        Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $badCommit -Download {
          param($Uri, $Destination, $ExpectedBytes)
          $script:commitDownloadCalls++
          [System.IO.File]::WriteAllBytes($Destination, $commitBytes)
        }
      } catch {
        $syncMsg = Get-BaseErrorText $_
      }
      Assert-True ($syncMsg -ceq 'Runtime Release must be bound to the locked GitHub repository and gitlink.') "sync must reject Commit '$badCommit' before fetch, got: '$syncMsg'"
      Assert-True ($script:commitDownloadCalls -eq 0) "malformed Commit '$badCommit' must not invoke downloader (got $script:commitDownloadCalls)"
    }

    $fxOk = New-SyncFixture -Name 'good-commit-format'
    Set-SyncManifest -Fixture $fxOk -Files @($commitEntry)
    $repoSlug = Assert-RuntimeReleaseLockIdentity -Lock $fxOk.Lock -Commit $fxOk.Commit
    Assert-True ($repoSlug -ceq 'Pinvou/pinvou3-windows-runtime') "valid lowercase 40-hex commit must return repo slug, got: $repoSlug"
  }

  Invoke-Case 'Manifest entry trailing-space segment rejection (line 503 segment loop)' {
    $payloadBytes = [System.Text.Encoding]::ASCII.GetBytes('trailing-space-payload')
    $entryFor = {
      param($relPath)
      [pscustomobject]@{
        path = $relPath
        bytes = $payloadBytes.Length
        sha256 = (Get-IndependentSha256 $payloadBytes)
        component = 'tool'
      }
    }

    # Unshimmed end-to-end refusal: space-bearing paths never reach download.
    foreach ($badPath in @('payload/bin /tool.exe', 'payload/tool.exe ', 'payload/tool .exe')) {
      $fx = New-SyncFixture -Name ('space-raw-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
      Set-SyncManifest -Fixture $fx -Files @(& $entryFor $badPath)
      $script:spaceDownloadCalls = 0
      $threw = $false
      try {
        Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $fx.Commit -Download {
          param($Uri, $Destination, $ExpectedBytes)
          $script:spaceDownloadCalls++
          [System.IO.File]::WriteAllBytes($Destination, $payloadBytes)
        }
      } catch { $threw = $true }
      Assert-True ($threw -and $script:spaceDownloadCalls -eq 0) "space-bearing path '$badPath' must be refused before download"
      Assert-True (-not [System.IO.File]::Exists((Get-ReleaseExtendedPath (Join-Path $fx.RuntimeDir $badPath)))) "refused path '$badPath' must not be materialized"
    }

    # Segment-loop isolation: Get-RuntimeReleaseChildPath's character whitelist
    # rejects spaces before the per-segment trailing-space loop runs. Replace it
    # temporarily with a containment-only path resolver for space-bearing entry
    # paths so removing $segment.EndsWith(' ') is observable on its own.
    $originalChildPath = (Get-Command Get-RuntimeReleaseChildPath -CommandType Function).ScriptBlock
    $containmentOnlyChildPath = {
      param([string]$Root, [string]$Relative)
      if ($Relative.Contains(' ')) {
        $base = [IO.Path]::GetFullPath($Root).TrimEnd('\', '/')
        $full = [IO.Path]::GetFullPath((Join-Path $base $Relative.Replace('/', [IO.Path]::DirectorySeparatorChar)))
        if (-not $full.StartsWith($base + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
          throw 'Windows runtime payload must remain inside its owned directory.'
        }
        return $full
      }
      & $originalChildPath -Root $Root -Relative $Relative
    }
    Set-Item -Path 'Function:\script:Get-RuntimeReleaseChildPath' -Value $containmentOnlyChildPath
    try {
      foreach ($trailingPath in @('payload/bin /tool.exe', 'payload/tool.exe ')) {
        $fx = New-SyncFixture -Name ('space-seg-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
        Set-SyncManifest -Fixture $fx -Files @(& $entryFor $trailingPath)
        $script:spaceDownloadCalls = 0
        $msg = ''
        try {
          Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $fx.Commit -Download {
            param($Uri, $Destination, $ExpectedBytes)
            $script:spaceDownloadCalls++
            [System.IO.File]::WriteAllBytes($Destination, $payloadBytes)
          }
        } catch { $msg = Get-BaseErrorText $_ }
        Assert-True ($msg -ceq 'Invalid runtime Release payload identity.') "trailing-space segment '$trailingPath' must throw segment identity error, got '$msg' (downloads=$script:spaceDownloadCalls)"
        Assert-True ($script:spaceDownloadCalls -eq 0) "trailing-space segment '$trailingPath' must fail before download (got $script:spaceDownloadCalls)"
      }

      # Positive control: a clean segment passes the same segment loop.
      $fxClean = New-SyncFixture -Name 'space-seg-clean-control'
      Set-SyncManifest -Fixture $fxClean -Files @(& $entryFor 'payload/bin/tool.exe')
      $script:spaceDownloadCalls = 0
      Sync-RuntimeReleaseAssets -RuntimeRoot $fxClean.RuntimeDir -CacheRoot $fxClean.CacheDir -Lock $fxClean.Lock -Commit $fxClean.Commit -Download {
        param($Uri, $Destination, $ExpectedBytes)
        $script:spaceDownloadCalls++
        [System.IO.File]::WriteAllBytes($Destination, $payloadBytes)
      }
      Assert-True ($script:spaceDownloadCalls -eq 1) 'clean non-trailing-space segment must materialize via downloader once'
    } finally {
      Set-Item -Path 'Function:\script:Get-RuntimeReleaseChildPath' -Value $originalChildPath
    }
  }

  Invoke-Case 'Sync-RuntimeReleaseAssets happy path, short temp names, and 24h orphan sweep' {
    $fx = New-SyncFixture -Name 'sync-happy'
    [void][System.IO.Directory]::CreateDirectory($fx.CacheDir)
    $orphanFile = Join-Path $fx.CacheDir ('.download-' + ('a' * 32))
    $freshFile = Join-Path $fx.CacheDir ('.download-' + ('b' * 32))
    $decoyDir = Join-Path $fx.CacheDir '.download-directory'
    $nonHexDecoy = Join-Path $fx.CacheDir '.download-stale-orphan'
    $upperHexDecoy = Join-Path $fx.CacheDir ('.download-' + ('C' * 32))
    [System.IO.File]::WriteAllText($orphanFile, 'stale')
    [System.IO.File]::WriteAllText($freshFile, 'fresh')
    [void][System.IO.Directory]::CreateDirectory($decoyDir)
    [System.IO.File]::WriteAllText($nonHexDecoy, 'keep')
    [System.IO.File]::WriteAllText($upperHexDecoy, 'keep')
    $decoyInner = Join-Path $decoyDir 'keep.bin'
    [System.IO.File]::WriteAllText($decoyInner, 'keep')
    [System.IO.File]::SetLastWriteTimeUtc($orphanFile, [DateTime]::UtcNow.AddDays(-2))
    [System.IO.File]::SetLastWriteTimeUtc($nonHexDecoy, [DateTime]::UtcNow.AddDays(-2))
    [System.IO.File]::SetLastWriteTimeUtc($upperHexDecoy, [DateTime]::UtcNow.AddDays(-2))

    $payloadBytes = [System.Text.Encoding]::ASCII.GetBytes('release-asset-payload')
    $entry = [pscustomobject]@{
      path = 'payload/nested/tool.zip'
      bytes = $payloadBytes.Length
      sha256 = (Get-IndependentSha256 $payloadBytes)
      component = 'tool'
    }
    Set-SyncManifest -Fixture $fx -Files @($entry)
    $script:happyDownloads = 0
    $mock = {
      param($Uri, $Destination, $ExpectedBytes)
      $script:happyDownloads++
      # Real transport receives only a short leaf temp name directly in CacheRoot.
      $leaf = [System.IO.Path]::GetFileName($Destination)
      if ($leaf -notmatch '^\.download-[0-9a-f]{32}$') { throw "temp download name too long or wrong: $leaf" }
      if ((Split-Path -Parent $Destination) -ne $fx.CacheDir) { throw 'download temp must live directly in CacheRoot' }
      [System.IO.File]::WriteAllBytes($Destination, $payloadBytes)
    }
    Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $fx.Commit -Download $mock
    Assert-True ($script:happyDownloads -eq 1) 'one uncached asset must be downloaded once'
    $targetPath = Join-Path $fx.RuntimeDir 'payload\nested\tool.zip'
    Assert-True (Test-RuntimeReleaseFile -Path $targetPath -Entry $entry) 'materialized target must verify size+sha'
    Assert-True (-not [System.IO.File]::Exists((Get-ReleaseExtendedPath $orphanFile))) 'stale .download-* orphan must be swept'
    Assert-True ([System.IO.File]::Exists((Get-ReleaseExtendedPath $freshFile))) 'fresh .download-* temp must survive sweep'
    Assert-True ([System.IO.File]::Exists((Get-ReleaseExtendedPath $decoyInner))) 'orphan sweep must never recurse into directories'
    Assert-True ([System.IO.File]::Exists((Get-ReleaseExtendedPath $nonHexDecoy))) 'non-hex .download-* name must survive tightened orphan sweep'
    Assert-True ([System.IO.File]::Exists((Get-ReleaseExtendedPath $upperHexDecoy))) 'uppercase-hex .download-* name must survive lowercase-N orphan sweep'

    Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $fx.Commit -Download $mock
    Assert-True ($script:happyDownloads -eq 1) 'verified target must be reused without another download'
  }

  Invoke-Case 'Test-RuntimeReleaseUseTunnel predicate table' {
    $httpProxy = [System.Net.WebProxy]::new([Uri]'http://proxy.example:8080')
    $httpsProxy = [System.Net.WebProxy]::new([Uri]'https://proxy.example:8443')
    Assert-True (-not (Test-RuntimeReleaseUseTunnel -Proxy $httpProxy -Bypassed $false -PSMajorVersion 5)) 'http proxy never uses manual tunnel'
    Assert-True (Test-RuntimeReleaseUseTunnel -Proxy $httpsProxy -Bypassed $false -PSMajorVersion 5) 'https proxy on PS 5.1 non-bypassed uses tunnel'
    Assert-True (-not (Test-RuntimeReleaseUseTunnel -Proxy $httpsProxy -Bypassed $true -PSMajorVersion 5)) 'https proxy bypassed must not tunnel'
    Assert-True (-not (Test-RuntimeReleaseUseTunnel -Proxy $httpsProxy -Bypassed $false -PSMajorVersion 7)) 'https proxy on pwsh 7 uses native HttpClient'
    Assert-True (-not (Test-RuntimeReleaseUseTunnel -Proxy $null -Bypassed $false -PSMajorVersion 5)) 'null proxy never tunnels'
    $defaultMajor = $PSVersionTable.PSVersion.Major
    $expectedDefault = ($null -ne $httpsProxy -and $defaultMajor -lt 6)
    Assert-True ((Test-RuntimeReleaseUseTunnel -Proxy $httpsProxy -Bypassed $false) -eq $expectedDefault) 'default PS major comes from runtime version'
  }

  # Loopback HTTP/1.1 server over TcpListener: no URLACL / elevation required
  # on Windows, works identically on macOS and Linux. Bind port 0 directly so
  # another process cannot claim a probe-released port before we bind it.
  $loopListener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
  $loopListener.Start()
  $loopPort = $loopListener.LocalEndpoint.Port
  $loopbackListener = $loopListener

  $loopbackState = [hashtable]::Synchronized(@{
    Stop = $false
    Mode = 'chain'
    EvilLocation = 'https://not-allowlisted.example/never-fetched'
    Body = [byte[]]([System.Text.Encoding]::ASCII.GetBytes('0123456789abcdef'))
    Paths = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
  })

  $serverScript = @'
param($State, $Listener)
function Read-HttpHead {
  param($Stream)
  $sb = New-Object System.Text.StringBuilder
  while ($true) {
    $b = $Stream.ReadByte()
    if ($b -lt 0) { return $null }
    [void]$sb.Append([char]$b)
    if ($sb.Length -ge 4) {
      $s = $sb.ToString()
      if ($s.EndsWith("`r`n`r`n")) { return $s }
    }
    if ($sb.Length -gt 65536) { return $null }
  }
}
try {
  while (-not $State.Stop) {
    $client = $null
    try {
      $client = $Listener.AcceptTcpClient()
      $stream = $client.GetStream()
      $head = Read-HttpHead -Stream $stream
      if ([string]::IsNullOrEmpty($head)) { $client.Dispose(); continue }
      $requestLine = $head.Split("`r`n")[0]
      $parts = $requestLine.Split(' ')
      $path = if ($parts.Count -ge 2) { [string]$parts[1] } else { '/' }
      [void]$State.Paths.Add($path)
      $mode = [string]$State.Mode
      if ($mode -eq 'evil' -or $mode -eq 'loop') {
        $loc = if ($mode -eq 'evil') { [string]$State.EvilLocation } else { '/loop' }
        $resp = "HTTP/1.1 302 Found`r`nLocation: $loc`r`nContent-Length: 0`r`nConnection: close`r`n`r`n"
        $bytes = [System.Text.Encoding]::ASCII.GetBytes($resp)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush()
      } elseif ($mode -eq 'sasredirect' -and $path -eq '/sas-start') {
        $loc = '/sas-hop2?sig=abc%2Bdef%3D%3D&rscd=attachment%3B+filename%3Dx.zip'
        $resp = "HTTP/1.1 302 Found`r`nLocation: $loc`r`nContent-Length: 0`r`nConnection: close`r`n`r`n"
        $bytes = [System.Text.Encoding]::ASCII.GetBytes($resp)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush()
      } elseif ($mode -eq 'truncated') {
        # Valid chunked framing carrying only 3 bytes when caller expects 16:
        # Content-Length is absent so the failure comes from exact-byte copy.
        $raw = [byte[]]([System.Text.Encoding]::ASCII.GetBytes("3`r`nabc`r`n0`r`n`r`n"))
        $hdr = [System.Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nTransfer-Encoding: chunked`r`nConnection: close`r`n`r`n")
        $stream.Write($hdr, 0, $hdr.Length)
        $stream.Write($raw, 0, $raw.Length)
        $stream.Flush()
      } else {
        $num = 0
        [void][int]::TryParse($path.TrimStart('/chain'.ToCharArray()), [ref]$num)
        if ($path.StartsWith('/chain/') -and $num -lt 5) {
          $next = $num + 1
          $resp = "HTTP/1.1 302 Found`r`nLocation: /chain/$next`r`nContent-Length: 0`r`nConnection: close`r`n`r`n"
          $bytes = [System.Text.Encoding]::ASCII.GetBytes($resp)
          $stream.Write($bytes, 0, $bytes.Length)
          $stream.Flush()
        } else {
          $bodyBytes = [byte[]]$State.Body
          $hdr = [System.Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nContent-Length: $($bodyBytes.Length)`r`nConnection: close`r`n`r`n")
          $stream.Write($hdr, 0, $hdr.Length)
          $stream.Write($bodyBytes, 0, $bodyBytes.Length)
          $stream.Flush()
        }
      }
      $client.Dispose()
    } catch {
      if ($State.Stop) { break }
      if ($null -ne $client) { try { $client.Dispose() } catch { } }
      Start-Sleep -Milliseconds 20
    }
  }
} finally {
  try { $Listener.Stop() } catch { }
}
'@

  $rs = [runspacefactory]::CreateRunspace()
  $rs.Open()
  $ps = [powershell]::Create()
  $ps.Runspace = $rs
  [void]$ps.AddScript($serverScript).AddArgument($loopbackState).AddArgument($loopListener)
  $handle = $ps.BeginInvoke()
  $loopbackServer = @{ Runspace = $rs; PowerShell = $ps; Handle = $handle }

  Invoke-Case 'ImportFunctionsOnly dot-sourcing never clobbers switch or runs main body' {
    $childScript = Join-Path $fixtureRoot ('import-only-' + [Guid]::NewGuid().ToString('N') + '.ps1')
    $rPath = $runtimeScripts.Replace("'", "''")
    $nPath = $nsisScripts.Replace("'", "''")
    $childBody = @"
`$ErrorActionPreference = 'Stop'
. '$rPath\init-submodule.ps1' -ImportFunctionsOnly
if (`$ImportFunctionsOnly -ne `$true) { throw 'init-submodule clobbered ImportFunctionsOnly' }
if (-not (Get-Command Sync-RuntimeReleaseAssets -ErrorAction SilentlyContinue)) { throw 'init-submodule import did not import release-assets functions' }
. '$rPath\resolve-runtime.ps1' -ImportFunctionsOnly
if (`$ImportFunctionsOnly -ne `$true) { throw 'resolve-runtime clobbered ImportFunctionsOnly' }
. '$nPath\stage-resources.ps1' -ImportFunctionsOnly
if (`$ImportFunctionsOnly -ne `$true) { throw 'stage-resources clobbered ImportFunctionsOnly' }
Write-Output 'ALL_IMPORT_ONLY_OK'
"@
    [System.IO.File]::WriteAllText($childScript, $childBody, [System.Text.Encoding]::UTF8)
    $hostExe = (Get-Process -Id $PID).Path
    $out = @(& $hostExe -NoProfile -ExecutionPolicy Bypass -File $childScript)
    Assert-True ($LASTEXITCODE -eq 0) "import-only child exited ${LASTEXITCODE}: $($out -join ' | ')"
    Assert-True (($out -join "`n") -ceq 'ALL_IMPORT_ONLY_OK') "import-only child must print only ALL_IMPORT_ONLY_OK, got: $($out -join ' | ')"
  }

  try {
    foreach ($key in @('HTTPS_PROXY', 'https_proxy', 'NO_PROXY', 'no_proxy')) {
      $savedProxyEnv[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
    }
    [Environment]::SetEnvironmentVariable('HTTPS_PROXY', $null, 'Process')
    [Environment]::SetEnvironmentVariable('https_proxy', $null, 'Process')
    [Environment]::SetEnvironmentVariable('NO_PROXY', '127.0.0.1', 'Process')
    [Environment]::SetEnvironmentVariable('no_proxy', '127.0.0.1', 'Process')
    Start-Sleep -Milliseconds 200

    $script:LoopbackFixturePort = $loopPort
    $script:AllowLoopbackFixture = $true
    $bodyLen = ([byte[]]$loopbackState.Body).Length

    Invoke-Case 'per-hop redirect allowlist rejects non-allowlisted hop 1 without fetching it (F2)' {
      foreach ($evil in @('http://evil.example/steal', 'https://not-allowlisted.example/steal', 'https://github.com.evil.example/x')) {
        $loopbackState.Mode = 'evil'
        $loopbackState.EvilLocation = $evil
        $before = $loopbackState.Paths.Count
        $dest = Join-Path $fixtureRoot ('evil-dest-' + [Guid]::NewGuid().ToString('N') + '.bin')
        $msg = ''
        try {
          Write-RuntimeReleaseDownload -Uri ([Uri]"http://127.0.0.1:$loopPort/start") -Destination $dest -ExpectedBytes $bodyLen
        } catch {
          $msg = Get-BaseErrorText $_
        }
        Assert-True ($msg -match 'approved GitHub HTTPS endpoint') "redirect to $evil must fail allowlist, got: $msg"
        Assert-True (($loopbackState.Paths.Count - $before) -eq 1) 'loopback server must serve only the first hop and never fetch target hop'
        Assert-True (-not [System.IO.File]::Exists((Get-ReleaseExtendedPath $dest))) 'failed redirect must not leave destination file'
      }
    }

    Invoke-Case 'redirect budget allows exactly 5 redirects and rejects more than 5' {
      $loopbackState.Mode = 'chain'
      $before = $loopbackState.Paths.Count
      $destOk = Join-Path $fixtureRoot ('chain-ok-' + [Guid]::NewGuid().ToString('N') + '.bin')
      Write-RuntimeReleaseDownload -Uri ([Uri]"http://127.0.0.1:$loopPort/chain/0") -Destination $destOk -ExpectedBytes $bodyLen
      Assert-True (($loopbackState.Paths.Count - $before) -eq 6) 'exact 5 redirects must make 6 requests (initial + 5)'
      $expectedSha = Get-IndependentSha256 ([byte[]]$loopbackState.Body)
      $gotSha = Get-IndependentSha256 ([System.IO.File]::ReadAllBytes($destOk))
      Assert-True ($gotSha -ceq $expectedSha) 'body after 5 redirects must match served bytes'

      $loopbackState.Mode = 'loop'
      $beforeLoop = $loopbackState.Paths.Count
      $destLoop = Join-Path $fixtureRoot ('chain-loop-' + [Guid]::NewGuid().ToString('N') + '.bin')
      $loopMsg = ''
      try {
        Write-RuntimeReleaseDownload -Uri ([Uri]"http://127.0.0.1:$loopPort/loop") -Destination $destLoop -ExpectedBytes $bodyLen
      } catch {
        $loopMsg = Get-BaseErrorText $_
      }
      Assert-True ($loopMsg -match 'Too many redirects') ">5 redirects must fail with redirect budget error (got: $loopMsg)"
      Assert-True (($loopbackState.Paths.Count - $beforeLoop) -eq 6) 'more than 5 redirects must stop after 6 requests'
      Assert-True (-not [System.IO.File]::Exists((Get-ReleaseExtendedPath $destLoop))) 'redirect loop failure must leave no destination file'
    }

    Invoke-Case 'HttpClient redirect preserves percent-encoded SAS query bytes on the wire' {
      $loopbackState.Mode = 'sasredirect'
      $before = $loopbackState.Paths.Count
      $destSas = Join-Path $fixtureRoot ('sas-' + [Guid]::NewGuid().ToString('N') + '.bin')
      Write-RuntimeReleaseDownload -Uri ([Uri]"http://127.0.0.1:$loopPort/sas-start") -Destination $destSas -ExpectedBytes $bodyLen
      Assert-True (($loopbackState.Paths.Count - $before) -eq 2) 'SAS redirect must make exactly 2 requests'
      $lastIdx = $loopbackState.Paths.Count - 1
      $hop2Target = [string]$loopbackState.Paths[$lastIdx]
      $expectedTarget = '/sas-hop2?sig=abc%2Bdef%3D%3D&rscd=attachment%3B+filename%3Dx.zip'
      Assert-True ($hop2Target -ceq $expectedTarget) "redirect wire target must preserve SAS percent-encoding, got: $hop2Target"
      $gotSas = Get-IndependentSha256 ([System.IO.File]::ReadAllBytes($destSas))
      Assert-True ($gotSas -ceq (Get-IndependentSha256 ([byte[]]$loopbackState.Body))) 'SAS hop 2 body must match served bytes'
    }

    Invoke-Case 'Write-RuntimeReleaseDownload deletes partial destination on body failure' {
      $loopbackState.Mode = 'truncated'
      $destPartial = Join-Path $fixtureRoot ('partial-' + [Guid]::NewGuid().ToString('N') + '.bin')
      $partMsg = ''
      try {
        Write-RuntimeReleaseDownload -Uri ([Uri]"http://127.0.0.1:$loopPort/body") -Destination $destPartial -ExpectedBytes $bodyLen
      } catch {
        $partMsg = Get-BaseErrorText $_
      }
      Assert-True ($partMsg -match 'locked size') "truncated 200 body must fail exact-byte lock (got: $partMsg)"
      Assert-True (-not [System.IO.File]::Exists((Get-ReleaseExtendedPath $destPartial))) 'partial destination must be deleted after failure'
    }
  } finally {
    $script:AllowLoopbackFixture = $false
    foreach ($key in $savedProxyEnv.Keys) {
      [Environment]::SetEnvironmentVariable($key, [string]$savedProxyEnv[$key], 'Process')
    }
    $loopbackState.Stop = $true
    try { $loopListener.Stop() } catch { }
    try {
      if ($loopbackServer.Handle.AsyncWaitHandle.WaitOne(5000)) {
        [void]$loopbackServer.PowerShell.EndInvoke($loopbackServer.Handle)
      }
    } catch { }
    $loopbackServer.PowerShell.Dispose()
    $loopbackServer.Runspace.Dispose()
  }

  Invoke-Case 'Test-VerifiedStageReusable same-size tamper and junction non-traversal (F5)' {
    $stageParentFixture = Join-Path $fixtureRoot 'verified-stage-parent'
    $script:stagingParent = $stageParentFixture
    $script:stagingRoot = Join-Path $stageParentFixture $stageId
    $script:stageManifestPath = Join-Path $script:stagingRoot '.stage-manifest.json'
    $script:generatedConfigPath = Join-Path $stageParentFixture 'tauri.generated.conf.json'
    $script:runtimeDescriptorPath = Join-Path $stageParentFixture 'runtime-descriptor.json'

    $vcRel = 'payload/vc_redist/VC_redist.x64.exe'
    $pyRel = 'expanded/python/python.exe'
    $libRel = 'expanded/poppler/support.dll'
    foreach ($pair in @(
      @($vcRel, 'vc-redist-bytes'),
      @($pyRel, 'python-exe-bytes'),
      @($libRel, 'abc')
    )) {
      $full = Join-Path $script:stagingRoot ($pair[0].Replace('/', [System.IO.Path]::DirectorySeparatorChar))
      [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($full))
      [System.IO.File]::WriteAllText($full, $pair[1], [System.Text.Encoding]::ASCII)
    }

    $trusted = @(Get-StagedRelativeFiles -Root $script:stagingRoot)
    Assert-True ($trusted.Count -ge 3) 'staging inventory fixture must list staged files'
    Write-StageManifest -Root $script:stagingRoot | Out-Null
    $markerPath = Join-Path $script:stagingRoot '.verified-lock'
    $manifestSha = Get-Sha256 -Path $script:stageManifestPath
    Write-Utf8WithoutBom -Path $markerPath -Content (Get-VerificationMarkerContent -StageManifestSha256 $manifestSha)
    $stageManifest = [pscustomobject]@{ stagedFiles = $trusted }
    Write-TauriOverlay -StageId $stageId
    Write-RuntimeDescriptor -Manifest $stageManifest -StageId $stageId

    $probe = { param($PythonRoot) $true }
    Assert-True (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe) 'clean verified fixture must be reusable'

    $libPath = Join-Path $script:stagingRoot ($libRel.Replace('/', [System.IO.Path]::DirectorySeparatorChar))
    [System.IO.File]::WriteAllText($libPath, 'xyz', [System.Text.Encoding]::ASCII)
    Assert-True (-not (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe)) 'same-size staged content tamper must make stage non-reusable'
    [System.IO.File]::WriteAllText($libPath, 'abc', [System.Text.Encoding]::ASCII)
    Assert-True (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe) 'restoring staged content restores reuse'

    # Link inside stage pointing outside: Get-LongPathFiles must not walk it.
    $outsideDir = Join-Path $fixtureRoot 'outside-canary'
    [void][System.IO.Directory]::CreateDirectory($outsideDir)
    $outsideFile = Join-Path $outsideDir 'outside-secret.bin'
    [System.IO.File]::WriteAllText($outsideFile, 'outside')
    $linkPath = Join-Path $script:stagingRoot 'expanded\linked-outside'
    $linkMade = $false
    try {
      if ($onWindows) {
        New-Item -ItemType Junction -Path $linkPath -Target $outsideDir -ErrorAction Stop | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $linkPath -Target $outsideDir -ErrorAction Stop | Out-Null
      }
      $linkMade = $true
    } catch {
      $linkMade = $false
    }
    if ($linkMade) {
      try {
        $walked = @(Get-LongPathFiles -Root $script:stagingRoot)
        Assert-True (@($walked | Where-Object { $_ -like '*linked-outside*' }).Count -eq 0) 'Get-LongPathFiles must not descend into link directories'
        Assert-True ([System.IO.File]::Exists((Get-ExtendedPath (Join-Path $linkPath 'outside-secret.bin')))) 'canary target still present before unlink'
        # Unlink only the link, never its target.
        [System.IO.Directory]::Delete((Get-ExtendedPath $linkPath), $false)
        Assert-True ([System.IO.File]::Exists((Get-ExtendedPath $outsideFile))) 'outside canary file must survive link deletion'
      } finally {
        $linkExt = Get-ExtendedPath $linkPath
        if ([System.IO.Directory]::Exists($linkExt)) {
          try { [System.IO.Directory]::Delete($linkExt, $false) } catch { }
        }
      }
    }

    # Pure-.NET Remove-TreeLongPath on a deep (>300 char) tree with read-only leaf and link.
    $deepTree = Join-Path $fixtureRoot 'deep-remove-tree'
    $cur = $deepTree
    $seg = 'seg-' + ('x' * 30)
    while ($cur.Length -le 300) {
      $cur = Join-Path $cur $seg
      [void][System.IO.Directory]::CreateDirectory((Get-ExtendedPath $cur))
    }
    $deepLeaf = Join-Path $cur 'leaf.bin'
    [System.IO.File]::WriteAllText((Get-ExtendedPath $deepLeaf), 'deep', [System.Text.Encoding]::ASCII)
    $deepItem = [System.IO.FileInfo]::new((Get-ExtendedPath $deepLeaf))
    $deepItem.IsReadOnly = $true
    Remove-TreeLongPath -Path $deepTree
    Assert-True (-not [System.IO.Directory]::Exists((Get-ExtendedPath $deepTree))) 'Remove-TreeLongPath must remove deep read-only tree'
    Remove-TreeLongPath -Path $deepTree -MissingOk
  }

  Invoke-Case 'Test-VerifiedStageReusable requires matching .verified-lock marker content' {
    $markerStageParent = Join-Path $fixtureRoot 'verified-marker-parent'
    $script:stagingParent = $markerStageParent
    $script:stagingRoot = Join-Path $markerStageParent $stageId
    $script:stageManifestPath = Join-Path $script:stagingRoot '.stage-manifest.json'
    $script:generatedConfigPath = Join-Path $markerStageParent 'tauri.generated.conf.json'
    $script:runtimeDescriptorPath = Join-Path $markerStageParent 'runtime-descriptor.json'

    foreach ($pair in @(@('payload/vc_redist/VC_redist.x64.exe', 'vc-redist-bytes'), @('expanded/python/python.exe', 'python-exe-bytes'))) {
      $fullFile = Join-Path $script:stagingRoot ($pair[0].Replace('/', [System.IO.Path]::DirectorySeparatorChar))
      [void][System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($fullFile))
      [System.IO.File]::WriteAllText($fullFile, $pair[1], [System.Text.Encoding]::ASCII)
    }

    $trusted = @(Get-StagedRelativeFiles -Root $script:stagingRoot)
    Write-StageManifest -Root $script:stagingRoot | Out-Null
    $markerPath = Join-Path $script:stagingRoot '.verified-lock'
    $manifestSha = Get-Sha256 -Path $script:stageManifestPath
    $goodMarker = Get-VerificationMarkerContent -StageManifestSha256 $manifestSha
    Write-Utf8WithoutBom -Path $markerPath -Content $goodMarker
    $stageManifest = [pscustomobject]@{ stagedFiles = $trusted }
    Write-TauriOverlay -StageId $stageId
    Write-RuntimeDescriptor -Manifest $stageManifest -StageId $stageId

    $probe = { param($PythonRoot) $true }
    Assert-True (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe) 'matching .verified-lock must allow verified stage reuse'

    # Payload files, .stage-manifest.json, overlay and descriptor all stay
    # byte-identical: only the .verified-lock marker changes. Removing and then
    # restoring the marker proves refusal came from the marker gate alone.
    Remove-Item -LiteralPath $markerPath -Force
    Assert-True (-not (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe)) 'missing .verified-lock must decline stage reuse even with intact verified payload'
    Assert-True (-not (Test-VerificationMarker -Path $markerPath -StageManifestSha256 $manifestSha)) 'Test-VerificationMarker must return false for a missing marker file'
    Write-Utf8WithoutBom -Path $markerPath -Content $goodMarker
    Assert-True (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe) 'restoring the exact marker must restore reuse without reseeding payload'

    Write-Utf8WithoutBom -Path $markerPath -Content (Get-VerificationMarkerContent -StageManifestSha256 ('d' * 64))
    Assert-True (-not (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe)) 'wrong stageManifestSha256 in .verified-lock must decline stage reuse'

    $wrongLockMarker = [ordered]@{
      schemaVersion = $verificationSchemaVersion
      sourceCommit = ([string]$lock.source.commit).ToLowerInvariant()
      manifestSha256 = ([string]$lock.manifest.sha256).ToLowerInvariant()
      lockFileSha256 = ('e' * 64)
      target = [string]$lock.target
      stageManifestSha256 = $manifestSha
    }
    Write-Utf8WithoutBom -Path $markerPath -Content (($wrongLockMarker | ConvertTo-Json -Depth 4) + "`n")
    Assert-True (-not (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe)) 'wrong lockFileSha256 in .verified-lock must decline stage reuse'
    Assert-True (-not (Test-VerificationMarker -Path $markerPath -StageManifestSha256 $manifestSha)) 'Test-VerificationMarker must reject mismatched lockFileSha256'

    Write-Utf8WithoutBom -Path $markerPath -Content $goodMarker
    Assert-True (Test-VerifiedStageReusable -Manifest $stageManifest -PythonDependencyProbe $probe) 'restoring valid marker after mismatch cases must restore reuse'
  }

  Invoke-Case 'NSIS null-override mapping and backslash destinationSpec normalization (F6)' {
    $keys = @('target/release/nsis-stage/resources/python/', 'resources/common/tool.zip', 'src-tauri/icons/icon.ico')
    $overrides = New-NsisResourceNullOverrides -SourceSpecs $keys
    Assert-True ($overrides.Count -eq $keys.Count) 'null-override map must contain every source key'
    foreach ($key in $keys) {
      Assert-True ($overrides.Contains($key)) "override map missing key: $key"
      Assert-True ($null -eq $overrides[$key]) "override for $key must be literal `$null so Tauri removes the mapping"
    }

    Assert-True ((ConvertTo-NsisRelativeSpec -Spec 'runtime\python\') -ceq 'runtime/python') 'backslash directory destinationSpec normalizes to forward slashes'
    Assert-True ((ConvertTo-NsisRelativeSpec -Spec '.\runtime\\node//') -ceq 'runtime/node') 'dot and repeated separator segments collapse'

    $srcRoot = Join-Path $fixtureRoot 'nsis-source'
    [void][System.IO.Directory]::CreateDirectory((Join-Path $srcRoot 'bin'))
    [void][System.IO.Directory]::CreateDirectory((Join-Path $srcRoot 'sub'))
    [System.IO.File]::WriteAllText((Join-Path $srcRoot 'bin/python.exe'), 'exe', [System.Text.Encoding]::ASCII)
    [System.IO.File]::WriteAllText((Join-Path $srcRoot 'sub/deep.txt'), 'txt', [System.Text.Encoding]::ASCII)

    $outsideSrc = Join-Path $fixtureRoot 'nsis-outside-src'
    [void][System.IO.Directory]::CreateDirectory($outsideSrc)
    [System.IO.File]::WriteAllText((Join-Path $outsideSrc 'outside.txt'), 'outside', [System.Text.Encoding]::ASCII)
    $srcLink = Join-Path $srcRoot 'linked'
    try {
      if ($onWindows) {
        New-Item -ItemType Junction -Path $srcLink -Target $outsideSrc -ErrorAction Stop | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $srcLink -Target $outsideSrc -ErrorAction Stop | Out-Null
      }
    } catch { }

    try {
      $mapped = @(Get-NsisMappedSourceFiles -SourcePath $srcRoot -DestinationSpec 'runtime\python\')
      $expectedStaged = @('runtime/python/bin/python.exe', 'runtime/python/sub/deep.txt')
      Assert-True ($mapped.Count -eq 2) "mapped inventory must contain 2 files without junction target files (got: $($mapped -join ', '))"
      $diff = @(Compare-Object -CaseSensitive -ReferenceObject $expectedStaged -DifferenceObject $mapped)
      Assert-True ($diff.Count -eq 0) 'normalized directory mapping must equal staged relative forward-slash paths'

      $caseOnlyDiff = @('Runtime/python/bin/python.exe', 'runtime/python/sub/deep.txt')
      $caseCmp = @(Compare-Object -CaseSensitive -ReferenceObject $caseOnlyDiff -DifferenceObject $mapped)
      Assert-True ($caseCmp.Count -gt 0) 'case-only path difference must fail -CaseSensitive comparison'
    } finally {
      $srcLinkExt = Get-StageExtendedPath $srcLink
      if ([System.IO.Directory]::Exists($srcLinkExt)) {
        try { [System.IO.Directory]::Delete($srcLinkExt, $false) } catch { }
      }
    }
  }

  Invoke-Case 'Clear-StagingTree per-entry cleanup and link unlinking cross-platform' {
    $canaryDir = Join-Path $fixtureRoot 'clear-canary'
    [void][System.IO.Directory]::CreateDirectory($canaryDir)
    $canaryFile = Join-Path $canaryDir 'keep.txt'
    [System.IO.File]::WriteAllText($canaryFile, 'keep', [System.Text.Encoding]::ASCII)
    $tree = Join-Path $fixtureRoot 'clear-tree'
    [void][System.IO.Directory]::CreateDirectory($tree)
    $leaf = Join-Path $tree 'sub/leaf.bin'
    [void][System.IO.Directory]::CreateDirectory((Split-Path -Parent $leaf))
    [System.IO.File]::WriteAllText($leaf, 'leaf', [System.Text.Encoding]::ASCII)
    $link = Join-Path $tree 'link-dir'
    try {
      if ($onWindows) {
        New-Item -ItemType Junction -Path $link -Target $canaryDir -ErrorAction Stop | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $link -Target $canaryDir -ErrorAction Stop | Out-Null
      }
    } catch { }
    Clear-StagingTree -Path $tree
    Assert-True (-not (Test-Path -LiteralPath $tree)) 'Clear-StagingTree must remove the staging root'
    Assert-True ([System.IO.File]::Exists((Get-StageExtendedPath $canaryFile))) 'Clear-StagingTree must never delete link target contents'
  }

  Invoke-Case 'Remove-TreeLongPath unlinks reparse-point root without touching target canary' {
    $outsideRoot = Join-Path $fixtureRoot 'root-link-target'
    [void][System.IO.Directory]::CreateDirectory((Join-Path $outsideRoot 'sub'))
    $canaryFile = Join-Path $outsideRoot 'canary.txt'
    [System.IO.File]::WriteAllText($canaryFile, 'outside-canary', [System.Text.Encoding]::ASCII)
    $canarySub = Join-Path $outsideRoot 'sub/nested.txt'
    [System.IO.File]::WriteAllText($canarySub, 'nested', [System.Text.Encoding]::ASCII)

    $linkRoot = Join-Path $fixtureRoot 'root-link'
    if ($onWindows) {
      New-Item -ItemType Junction -Path $linkRoot -Target $outsideRoot -ErrorAction Stop | Out-Null
    } else {
      New-Item -ItemType SymbolicLink -Path $linkRoot -Target $outsideRoot -ErrorAction Stop | Out-Null
    }
    # Pass a trailing separator to also pin root normalization before inspection.
    Remove-TreeLongPath -Path ($linkRoot + [System.IO.Path]::DirectorySeparatorChar)
    Assert-True ($null -eq (Get-Item -LiteralPath $linkRoot -Force -ErrorAction SilentlyContinue)) 'reparse-point root link itself must be unlinked'
    Assert-True ([System.IO.File]::Exists($canaryFile) -and [System.IO.File]::Exists($canarySub)) 'outside canary files must survive root link removal'

    # Dangling reparse-point root: create the link to a real directory, then
    # delete the target so PS 5.1 target-existence checks never interfere.
    $danglingTarget = Join-Path $fixtureRoot 'soon-dangling-target'
    [void][System.IO.Directory]::CreateDirectory($danglingTarget)
    $danglingRoot = Join-Path $fixtureRoot 'root-link-dangling'
    try {
      if ($onWindows) {
        New-Item -ItemType Junction -Path $danglingRoot -Target $danglingTarget -ErrorAction Stop | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $danglingRoot -Target $danglingTarget -ErrorAction Stop | Out-Null
      }
      Remove-Item -LiteralPath $danglingTarget -Recurse -Force
      Remove-TreeLongPath -Path $danglingRoot -MissingOk
      Assert-True ($null -eq (Get-Item -LiteralPath $danglingRoot -Force -ErrorAction SilentlyContinue)) 'dangling reparse-point root must be removed'
    } catch {
      if ($_.Exception.Message -notmatch 'Administrator|privilege|elevation|Symlink|SymbolicLink') { throw }
    }

    $missingWithoutFlagThrew = $false
    try {
      Remove-TreeLongPath -Path (Join-Path $fixtureRoot 'definitely-missing-root')
    } catch { $missingWithoutFlagThrew = $true }
    Assert-True $missingWithoutFlagThrew 'missing root without -MissingOk must still throw'
  }

  Invoke-Case 'init-submodule child process runs CacheKeyOnly and full main body without ImportFunctionsOnly' {
    $fixtureRepo = Join-Path $fixtureRoot 'init-production-fixture'
    $fixtureScripts = Join-Path $fixtureRepo 'pinvou3-app/src-tauri/packaging/windows/runtime/scripts'
    $fixtureLockDir = Join-Path $fixtureRepo 'pinvou3-app/src-tauri/config/platforms/windows/runtime'
    [void][System.IO.Directory]::CreateDirectory($fixtureScripts)
    [void][System.IO.Directory]::CreateDirectory($fixtureLockDir)
    Copy-Item -LiteralPath (Join-Path $runtimeScripts 'init-submodule.ps1') -Destination (Join-Path $fixtureScripts 'init-submodule.ps1')
    Copy-Item -LiteralPath (Join-Path $runtimeScripts 'release-assets.ps1') -Destination (Join-Path $fixtureScripts 'release-assets.ps1')
    $fixtureInit = Join-Path $fixtureScripts 'init-submodule.ps1'

    $subDir = Join-Path $fixtureRepo 'private-runtimes/windows'
    [void][System.IO.Directory]::CreateDirectory($subDir)
    [System.IO.File]::WriteAllText((Join-Path $subDir 'README.txt'), 'fixture runtime', [System.Text.Encoding]::ASCII)
    & git -C $subDir init -q
    Assert-True ($LASTEXITCODE -eq 0) 'fixture submodule git init failed'
    & git -C $subDir config user.email 'fixture@example.com'
    & git -C $subDir config user.name 'Fixture'
    & git -C $subDir config commit.gpgsign false
    & git -C $subDir add README.txt
    & git -C $subDir commit -q -m 'fixture submodule commit'
    $commitOut = & git -C $subDir rev-parse HEAD
    Assert-True ($LASTEXITCODE -eq 0) 'fixture submodule commit failed'
    $fixtureCommit = ([string]($commitOut | Select-Object -Last 1)).Trim().ToLowerInvariant()

    $assetBytes = [System.Text.Encoding]::ASCII.GetBytes('production-main-body-payload-bytes')
    $assetSha = Get-IndependentSha256 $assetBytes
    $assetRel = 'payload/core/tool.zip'
    $manifestDoc = [ordered]@{
      schemaVersion = 2
      target = 'windows-x86_64'
      files = @([pscustomobject]@{ path = $assetRel; bytes = $assetBytes.Length; sha256 = $assetSha; component = 'core' })
    }
    $manifestPath = Join-Path $subDir 'windows-runtime.manifest.json'
    [System.IO.File]::WriteAllText($manifestPath, ($manifestDoc | ConvertTo-Json -Depth 5), [System.Text.UTF8Encoding]::new($false))
    $manifestSha = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $lockDoc = [ordered]@{
      schemaVersion = 2
      target = 'windows-x86_64'
      source = [ordered]@{ type = 'git-submodule'; path = 'private-runtimes/windows'; url = 'https://github.com/Pinvou/pinvou3-windows-runtime.git'; commit = $fixtureCommit }
      manifest = [ordered]@{ path = 'windows-runtime.manifest.json'; sha256 = $manifestSha }
      vcRedist = [ordered]@{ minimumVersion = '14.51.36247.0' }
    }
    $lockPath = Join-Path $fixtureLockDir 'x86_64.lock.json'
    [System.IO.File]::WriteAllText($lockPath, ($lockDoc | ConvertTo-Json -Depth 6), [System.Text.UTF8Encoding]::new($false))
    $lockShaPrefix = (Get-FileHash -LiteralPath $lockPath -Algorithm SHA256).Hash.ToLowerInvariant().Substring(0, 16)

    # Seed only the content cache, not the target, so the main body must run
    # Sync-RuntimeReleaseAssets to materialize the payload offline from cache.
    $releaseCache = Join-Path $fixtureRepo 'pinvou3-app/src-tauri/target/windows-runtime/release-assets'
    [void][System.IO.Directory]::CreateDirectory($releaseCache)
    [System.IO.File]::WriteAllBytes((Join-Path $releaseCache $assetSha), $assetBytes)

    & git -C $fixtureRepo init -q
    Assert-True ($LASTEXITCODE -eq 0) 'fixture superproject git init failed'
    & git -C $fixtureRepo update-index --add --info-only --cacheinfo "160000,$fixtureCommit,private-runtimes/windows"
    Assert-True ($LASTEXITCODE -eq 0) 'fixture gitlink index entry failed'

    $hostExe = (Get-Process -Id $PID).Path
    $keyOut = @(& $hostExe -NoProfile -ExecutionPolicy Bypass -File $fixtureInit -CacheKeyOnly 2>&1)
    $keyExit = $LASTEXITCODE
    $keyText = (($keyOut | Where-Object { $_ -is [string] }) -join "`n").Trim()
    $expectedKey = "pinvou3-windows-runtime-v6-$fixtureCommit-$lockShaPrefix"
    Assert-True ($keyExit -eq 0) "init-submodule -CacheKeyOnly child exited ${keyExit}: $($keyOut -join ' | ')"
    Assert-True ($keyText -ceq $expectedKey) "init-submodule -CacheKeyOnly must emit non-empty exact cache key, got '$keyText'"

    $mainOut = @(& $hostExe -NoProfile -ExecutionPolicy Bypass -File $fixtureInit 2>&1)
    $mainExit = $LASTEXITCODE
    $mainText = ($mainOut -join "`n")
    Assert-True ($mainExit -eq 0) "init-submodule production child exited ${mainExit}: $mainText"
    Assert-True ($mainText.Contains("PINVOU3_WINDOWS_RUNTIME_CACHE_KEY=$expectedKey")) "production child must emit cache key, got: $mainText"
    $materialized = Join-Path $subDir $assetRel
    Assert-True (Test-RuntimeReleaseFile -Path $materialized -Entry ([pscustomobject]@{ bytes = $assetBytes.Length; sha256 = $assetSha })) 'production main body must materialize and verify the payload asset'
  }

  Invoke-Case 'Sync-RuntimeReleaseAssets sweeps only stale .materialize-* temps reparse-safely' {
    $fx = New-SyncFixture -Name 'materialize-sweep'
    $assetBytes = [System.Text.Encoding]::ASCII.GetBytes('materialize-sweep-payload')
    $entry = [pscustomobject]@{
      path = 'payload/sub/materialize-check.zip'
      bytes = $assetBytes.Length
      sha256 = (Get-IndependentSha256 $assetBytes)
      component = 'tool'
    }
    Set-SyncManifest -Fixture $fx -Files @($entry)
    # Pre-seed the content cache only: first sync materializes offline from cache,
    # second sync is a warm target reuse hit (sweep must run on both).
    [void][System.IO.Directory]::CreateDirectory($fx.CacheDir)
    [System.IO.File]::WriteAllBytes((Join-Path $fx.CacheDir $entry.sha256), $assetBytes)

    $targetParent = Join-Path $fx.RuntimeDir 'payload/sub'
    $canaryOutside = Join-Path $fixtureRoot 'materialize-outside-canary'
    [void][System.IO.Directory]::CreateDirectory($canaryOutside)
    $outsideCanaryFile = Join-Path $canaryOutside 'canary.txt'
    [System.IO.File]::WriteAllText($outsideCanaryFile, 'keep', [System.Text.Encoding]::ASCII)

    $seedOrphans = {
      $staleDir = Join-Path $targetParent ('.materialize-' + [Guid]::NewGuid().ToString('N'))
      $staleFile = Join-Path $targetParent ('.materialize-' + [Guid]::NewGuid().ToString('N'))
      $freshDir = Join-Path $targetParent ('.materialize-' + [Guid]::NewGuid().ToString('N'))
      $freshFile = Join-Path $targetParent ('.materialize-' + [Guid]::NewGuid().ToString('N'))
      $decoyDir = Join-Path $targetParent '.materialize-not-a-guid'
      $linkDir = Join-Path $targetParent ('.materialize-' + [Guid]::NewGuid().ToString('N'))
      New-Item -ItemType Directory -Path $staleDir, $freshDir, $decoyDir -Force | Out-Null
      [System.IO.File]::WriteAllText((Join-Path $staleDir 'partial.bin'), 'partial', [System.Text.Encoding]::ASCII)
      # Reparse point inside a stale temp dir pointing outside: must be unlinked,
      # never followed into canaryOutside.
      $innerLink = Join-Path $staleDir 'inner-link'
      if ($onWindows) {
        New-Item -ItemType Junction -Path $innerLink -Target $canaryOutside -ErrorAction SilentlyContinue | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $innerLink -Target $canaryOutside -ErrorAction SilentlyContinue | Out-Null
      }
      [System.IO.File]::WriteAllText($staleFile, 'partial-file', [System.Text.Encoding]::ASCII)
      [System.IO.File]::WriteAllText($freshFile, 'active', [System.Text.Encoding]::ASCII)
      [System.IO.File]::SetLastWriteTimeUtc($staleFile, [DateTime]::UtcNow.AddDays(-2))
      [System.IO.Directory]::SetLastWriteTimeUtc($staleDir, [DateTime]::UtcNow.AddDays(-2))
      if ($onWindows) {
        New-Item -ItemType Junction -Path $linkDir -Target $canaryOutside -ErrorAction SilentlyContinue | Out-Null
      } else {
        New-Item -ItemType SymbolicLink -Path $linkDir -Target $canaryOutside -ErrorAction SilentlyContinue | Out-Null
      }
      if (Test-Path -LiteralPath $linkDir) {
        [System.IO.Directory]::SetLastWriteTimeUtc($linkDir, [DateTime]::UtcNow.AddDays(-2))
      }
      return [pscustomobject]@{
        StaleDir = $staleDir; StaleFile = $staleFile
        FreshDir = $freshDir; FreshFile = $freshFile
        DecoyDir = $decoyDir; LinkDir = $linkDir
      }
    }

    foreach ($phase in @('cold-materialize', 'warm-reuse')) {
      $seeded = & $seedOrphans
      Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $fx.CacheDir -Lock $fx.Lock -Commit $fx.Commit -Download {
        param($u, $d, $b) throw 'materialize sweep fixture must never hit the downloader when cache is seeded'
      }
      Assert-True (-not [IO.Directory]::Exists($seeded.StaleDir) -and -not (Test-Path -LiteralPath $seeded.StaleDir)) "$phase`: stale .materialize-* directory must be swept"
      Assert-True (-not [IO.File]::Exists($seeded.StaleFile) -and -not (Test-Path -LiteralPath $seeded.StaleFile)) "$phase`: stale .materialize-* file must be swept"
      Assert-True (Test-Path -LiteralPath $seeded.FreshDir) "$phase`: fresh .materialize-* directory must survive"
      Assert-True (Test-Path -LiteralPath $seeded.FreshFile) "$phase`: fresh .materialize-* file must survive"
      Assert-True (Test-Path -LiteralPath $seeded.DecoyDir) "$phase`: non-matching .materialize-* name must survive"
      Assert-True ([IO.File]::Exists($outsideCanaryFile)) "$phase`: outside canary file must survive sweep and inner-link unlink"
      foreach ($freshTemp in @($seeded.FreshDir, $seeded.FreshFile)) {
        Remove-Item -LiteralPath $freshTemp -Force -Recurse -ErrorAction SilentlyContinue
      }
    }
    Assert-True (Test-RuntimeReleaseFile -Path (Join-Path $fx.RuntimeDir $entry.path) -Entry $entry) 'materialized target must verify after sweep sync'
    # Clean up the surviving root-level link without following it.
    if ([IO.Directory]::Exists((Get-ReleaseExtendedPath $seeded.LinkDir))) {
      [IO.Directory]::Delete((Get-ReleaseExtendedPath $seeded.LinkDir), $false)
    }
  }

  Invoke-Case 'Lexical path normalization folds long synthetic strings and device prefixes without GetFullPath' {
    $longSeg = ('s' * 220) + '-leaf.txt'
    $winPath = 'C:\checkout\stage\.\node\' + ('..' + '\' + 'node\') + 'pkg\' + $longSeg
    $winGot = ConvertTo-LexicalFullPath -Path $winPath -WindowsStyle $true
    Assert-True ($winGot -ceq ('C:\checkout\stage\node\pkg\' + $longSeg)) "Windows lexical fold mismatch: $winGot"
    $winLen = ('C:\deep\' + ('d' * 120) + '\' + ('e' * 120) + '\' + ('f' * 120) + '\' + $longSeg)
    Assert-True ($winLen.Length -gt 400) 'synthetic Windows path fixture must exceed 400 chars'
    Assert-True ((ConvertTo-LexicalFullPath -Path $winLen -WindowsStyle $true) -ceq $winLen) 'long Windows path must round-trip lexically unchanged'
    $extGot = ConvertTo-LexicalFullPath -Path ('\\?\' + $winPath) -WindowsStyle $true
    Assert-True ($extGot -ceq $winGot -and -not $extGot.StartsWith('\\?\', [StringComparison]::Ordinal)) "\\\\?\\ drive prefix must strip by shape, got: $extGot"
    $uncGot = ConvertTo-LexicalFullPath -Path ('\\?\UNC\server\share\stage\.\a\..\b\' + $longSeg) -WindowsStyle $true
    Assert-True ($uncGot -ceq ('\\server\share\stage\b\' + $longSeg)) "\\\\?\\UNC prefix must map to plain UNC and fold segments, got: $uncGot"
    $uncRootClamp = ConvertTo-LexicalFullPath -Path '\\?\UNC\server\share\..\..\up.txt' -WindowsStyle $true
    Assert-True ($uncRootClamp -ceq '\\server\share\up.txt') "UNC share root must clamp '..' segments, got: $uncRootClamp"
    $posixGot = ConvertTo-LexicalFullPath -Path ('/stage/./a/../b/' + $longSeg) -WindowsStyle $false
    Assert-True ($posixGot -ceq ('/stage/b/' + $longSeg)) "POSIX lexical fold mismatch: $posixGot"
    $rootClamp = ConvertTo-LexicalFullPath -Path '/../../etc/hosts' -WindowsStyle $false
    Assert-True ($rootClamp -ceq '/etc/hosts') "POSIX root must clamp '..' above root, got: $rootClamp"

    # Containment and relativization on deep paths and extended prefixes.
    $deepRoot = Join-Path $fixtureRoot 'lexical-stage-root'
    $deepChild = Join-Path $deepRoot (($longSeg.Replace('\', [string][IO.Path]::DirectorySeparatorChar)) + [IO.Path]::DirectorySeparatorChar + 'child.bin')
    Assert-ChildPath -Root $deepRoot -Path $deepChild
    $relDeep = Get-RelativeStagePath -Root ($deepRoot + [IO.Path]::DirectorySeparatorChar) -Path $deepChild
    Assert-True ($relDeep -ceq ($longSeg + '/child.bin')) "relative deep path mismatch: $relDeep"
    $siblingThrew = $false
    try { Assert-ChildPath -Root $deepRoot -Path ($deepRoot + '2' + [IO.Path]::DirectorySeparatorChar + 'escape.bin') } catch { $siblingThrew = $true }
    Assert-True $siblingThrew 'Assert-ChildPath must reject prefix-sibling escape on deep paths'
    $relSiblingThrew = $false
    try { Get-RelativeStagePath -Root $deepRoot -Path (Join-Path $fixtureRoot 'outside.bin') | Out-Null } catch { $relSiblingThrew = ($_.Exception.Message -match 'outside the Windows runtime staging root') }
    Assert-True $relSiblingThrew 'Get-RelativeStagePath must reject outside paths'
    if ($onWindows) {
      $extRel = Get-RelativeStagePath -Root ('\\?\' + $deepRoot) -Path $deepChild
      Assert-True ($extRel -ceq $relDeep) "extended root relativization mismatch: $extRel"
      Assert-ChildPath -Root ('\\?\' + $deepRoot) -Path ('\\?\' + $deepChild)
    }

    # Release lexical helper + deep child path resolution (no unprefixed GetFullPath).
    $relChildGot = ConvertTo-ReleaseLexicalPath -Path ('\\?\' + $winPath) -WindowsStyle $true
    Assert-True ($relChildGot -ceq $winGot) "release lexical UNC/device normalization mismatch: $relChildGot"
    $synDeepRoot = if ($onWindows) { 'C:\' + ('r' * 150) + '\cache-root' } else { '/tmp/' + ('r' * 150) + '/cache-root' }
    $synTarget = Get-RuntimeReleaseChildPath -Root $synDeepRoot -Relative 'payload/sub/tool.zip'
    Assert-True ($synTarget -ceq ((ConvertTo-ReleaseLexicalPath $synDeepRoot).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar + 'payload' + [IO.Path]::DirectorySeparatorChar + 'sub' + [IO.Path]::DirectorySeparatorChar + 'tool.zip')) "deep synthetic release child mismatch: $synTarget"
    $relBadThrew = $false
    try { Get-RuntimeReleaseChildPath -Root $synDeepRoot -Relative 'payload/../escape.zip' | Out-Null } catch { $relBadThrew = $true }
    Assert-True $relBadThrew 'release child resolver must reject traversal segments'
  }

  Invoke-Case 'Extended path helper and relative mapping fold dot segments before extended prefix' {
    # Get-ExtendedPath is string-only for Windows drive/UNC inputs, so these
    # assertions exercise the exact Win32 extended strings cross-platform.
    $plainWithDot = 'C:\stage\.\root\sub\..\leaf'
    $expectedPlain = 'C:\stage\root\leaf'
    Assert-True ((Get-ExtendedPath $plainWithDot) -ceq ('\\?\' + $expectedPlain)) "Get-ExtendedPath must fold dot segments before prefixing, got: $(Get-ExtendedPath $plainWithDot)"
    $alreadyExtWithDot = '\\?\C:\stage\.\root\sub\..\leaf'
    Assert-True ((Get-ExtendedPath $alreadyExtWithDot) -ceq ('\\?\' + $expectedPlain)) "already-extended path with dot segment must not be double-prefixed or keep dot segment, got: $(Get-ExtendedPath $alreadyExtWithDot)"
    $extOnce = Get-ExtendedPath $plainWithDot
    Assert-True ((Get-ExtendedPath $extOnce) -ceq $extOnce) 'Get-ExtendedPath must be idempotent for extended inputs'
    $uncExt = Get-ExtendedPath '\\srv\share\.\stage\a\..\b\file.js'
    Assert-True ($uncExt -ceq '\\?\UNC\srv\share\stage\b\file.js') "UNC extended path must fold dot segments after share root, got: $uncExt"
    Assert-True ((Get-ExtendedPath '\\?\UNC\srv\share\.\stage\a\..\b\file.js') -ceq $uncExt) 'already-extended UNC input must normalize to identical extended UNC string'
    $uncShareRoot = Get-ExtendedPath '\\?\UNC\srv\share'
    Assert-True ($uncShareRoot -ceq '\\?\UNC\srv\share') "UNC share root without tail must not gain trailing backslash artifacts, got: $uncShareRoot"

    # Pure string root/child mapping across namespace, '.' segments, trailing
    # separators and drive casing (OrdinalIgnoreCase containment).
    $rel = Get-RelativeStagePath -Root 'C:\root\.\sub\' -Path '\\?\C:\root\sub\deep\file.js'
    Assert-True ($rel -ceq 'deep/file.js') "dot-containing plain root vs extended child relativization failed: '$rel'"
    $rel2 = Get-RelativeStagePath -Root '\\?\C:\ROOT\sub' -Path 'c:\root\.\sub\deep\.\file.js'
    Assert-True ($rel2 -ceq 'deep/file.js') "extended root with casing difference vs dot-containing plain child failed: '$rel2'"
    $rel3 = Get-RelativeStagePath -Root '\\?\UNC\srv\share\stage\.\node\' -Path '\\srv\share\stage\node\pkg\index.js'
    Assert-True ($rel3 -ceq 'pkg/index.js') "UNC extended root with dot vs plain UNC child failed: '$rel3'"
    $rel4 = Get-RelativeStagePath -Root 'C:\stage\parent\.\deep-staged-verify' -Path 'C:\stage\parent\deep-staged-verify\expanded\node\a.js'
    Assert-True ($rel4 -ceq 'expanded/node/a.js') "parent with dot child root must relativize against normalized enumerated path: '$rel4'"
    $relDeepSynthetic = ('expanded/' + ('d' * 180) + '/file.js')
    $relLong = Get-RelativeStagePath -Root ('\\?\' + $expectedPlain + '\.') -Path ($expectedPlain + '\' + $relDeepSynthetic.Replace('/', '\'))
    Assert-True ($relLong -ceq $relDeepSynthetic) "long relative path across '\\?\\...\\.' root mismatched: $relLong"

    Assert-ChildPath -Root 'C:\root\.\sub\' -Path '\\?\C:\root\sub\deep\file.js'
    Assert-ChildPath -Root '\\?\C:\root\sub' -Path 'c:\root\.\sub\deep\file.js'
    Assert-ChildPath -Root '\\?\UNC\srv\share\stage\.\node' -Path '\\srv\share\stage\node\pkg\index.js'
    foreach ($outsidePair in @(
      @('C:\root\.\sub', 'C:\root\sub2\escape.js'),
      @('\\?\C:\root\sub', '\\?\C:\root\sub\..\escape.js'),
      @('\\?\UNC\srv\share\stage', '\\srv\share\other\escape.js')
    )) {
      $outsideThrew = $false
      try { Assert-ChildPath -Root $outsidePair[0] -Path $outsidePair[1] } catch { $outsideThrew = $true }
      Assert-True $outsideThrew "containment must reject outside pair: $($outsidePair -join ' | ')"
      $relThrew = $false
      try { Get-RelativeStagePath -Root $outsidePair[0] -Path $outsidePair[1] | Out-Null } catch { $relThrew = $true }
      Assert-True $relThrew "Get-RelativeStagePath must reject outside pair: $($outsidePair -join ' | ')"
    }
  }

  Invoke-Case 'Extended device-prefix root pipeline yields plain relative keys without provider path calls' {
    $winPlainRoot = 'C:\mock-stage-parent\deep-staged-verify'
    $extRoot = '\\?\' + $winPlainRoot
    $dotExtRoot = '\\?\C:\mock-stage-parent\.\deep-staged-verify\'
    $uncPlainRoot = '\\srv\share\mock-stage\deep-staged-verify'
    $uncExtRoot = '\\?\UNC\srv\share\mock-stage\deep-staged-verify'
    $relExpected = @('expanded/node/pkg/a.js', 'expanded/node/pkg/sub/b.js')

    $script:mockLongPathRoots = [System.Collections.Generic.List[string]]::new()
    $script:mockReturnExtendedChildren = $true
    $script:mockWalkRoot = $winPlainRoot
    $originalGetLongPathFiles = (Get-Command Get-LongPathFiles -CommandType Function).ScriptBlock
    $mockLongPathFiles = {
      param([string]$Root)
      $script:mockLongPathRoots.Add($Root)
      $base = $Root.TrimEnd('\', '/')
      $children = @(($base + '\expanded\node\pkg\a.js'), ($base + '\expanded\node\pkg\sub\b.js'))
      if ($script:mockReturnExtendedChildren) {
        $children = @($children | ForEach-Object {
          if ($_.StartsWith('\\', [StringComparison]::Ordinal)) { '\\?\UNC\' + $_.Substring(2) } else { '\\?\' + $_ }
        })
      }
      return $children
    }
    Set-Item -Path 'Function:\script:Get-LongPathFiles' -Value $mockLongPathFiles
    try {
      # Extended and plain child results must relativize identically against
      # every root spelling; Get-StagedRelativePaths must never call Test-Path
      # or Join-Path on a \\?\\ root (PS 5.1 provider mangles \\?\\ prefixes).
      foreach ($case in @(
        @{ Root = $extRoot; ExpectedBase = $winPlainRoot },
        @{ Root = $winPlainRoot; ExpectedBase = $winPlainRoot },
        @{ Root = $dotExtRoot; ExpectedBase = $winPlainRoot },
        @{ Root = $winPlainRoot + '\.\'; ExpectedBase = $winPlainRoot },
        @{ Root = $uncPlainRoot + '\.'; ExpectedBase = $uncPlainRoot },
        @{ Root = $uncExtRoot + '\'; ExpectedBase = $uncPlainRoot }
      )) {
        foreach ($returnExt in @($true, $false)) {
          $script:mockReturnExtendedChildren = $returnExt
          $script:mockLongPathRoots.Clear()
          $got = @(Get-StagedRelativePaths -Root $case.Root)
          Assert-True ($got.Count -eq 2 -and $got[0] -ceq $relExpected[0] -and $got[1] -ceq $relExpected[1]) "Get-StagedRelativePaths keys mismatch for root '$($case.Root)' (returnExt=$returnExt): got $($got -join ',')"
          Assert-True ($script:mockLongPathRoots.Count -eq 1 -and $script:mockLongPathRoots[0] -ceq $case.ExpectedBase) "Get-LongPathFiles must receive canonical plain dot-free root '$($case.ExpectedBase)', got '$($script:mockLongPathRoots -join ';')'"

          # Simulate Test-StagedFilesAgainstTrustedManifest's key-set compare:
          # manifest relative keys and enumerated relative keys must be identical.
          $expectedSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
          foreach ($relKey in $relExpected) { [void]$expectedSet.Add($relKey) }
          foreach ($actualKey in $got) {
            Assert-True ($expectedSet.Contains($actualKey)) "enumerated relative key '$actualKey' is not in manifest key set for root '$($case.Root)'"
          }
        }
      }
    } finally {
      Set-Item -Path 'Function:\script:Get-LongPathFiles' -Value $originalGetLongPathFiles
    }
  }

  Invoke-Case 'Deep >MAX_PATH staged files verify, relativize and extract via long-path helpers (P1 #1)' {
    $deepRoot = Join-Path $fixtureRoot 'deep-staged-verify'
    $deepRelDir = 'expanded/node/' + (('node_modules/pkg-' + ('x' * 30)) + '/') * 4 + 'leaf-dir'
    $relPaths = @(
      ($deepRelDir + '/module-a.js'),
      ($deepRelDir + '/sub/module-b.js')
    )
    foreach ($rp in $relPaths) {
      $full = Join-Path $deepRoot ($rp.Replace('/', [IO.Path]::DirectorySeparatorChar))
      Assert-True ($full.Length -gt 300) "staged fixture must exceed 300 chars (len=$($full.Length)) for PS 5.1 long-path regression"
      [void][IO.Directory]::CreateDirectory((Get-ExtendedPath (Get-ReleasePlainParentPath $full)))
      [IO.File]::WriteAllText((Get-ExtendedPath $full), ('payload:' + $rp), [Text.Encoding]::UTF8)
    }
    $expectedRel = @($relPaths | Sort-Object)
    $gotRel = @(Get-StagedRelativePaths -Root $deepRoot)
    Assert-True (($gotRel -join '|') -ceq ($expectedRel -join '|')) "Get-StagedRelativePaths deep mismatch: $($gotRel -join ',')"

    # Get-StagedRelativeFiles + Test-StagedFilesAgainstTrustedManifest over deep files.
    $stagedFiles = @(Get-StagedRelativeFiles -Root $deepRoot)
    Assert-True ($stagedFiles.Count -eq 2) 'deep staged file inventory must hash 2 files'
    $verified = Test-StagedFilesAgainstTrustedManifest -Root $deepRoot -TrustedEntries $stagedFiles
    Assert-True ($null -ne $verified -and @($verified).Count -eq 2) 'Test-StagedFilesAgainstTrustedManifest must verify deep staged files via extended paths'
    $rootVariants = @(
      $deepRoot,
      ($deepRoot + [IO.Path]::DirectorySeparatorChar),
      (Join-Path (Split-Path -Parent $deepRoot) ('.' + [IO.Path]::DirectorySeparatorChar + 'deep-staged-verify')),
      (Join-Path (Split-Path -Parent $deepRoot) ('.' + [IO.Path]::DirectorySeparatorChar + 'deep-staged-verify' + [IO.Path]::DirectorySeparatorChar))
    )
    if ($onWindows) {
      $rootVariants += ('\\?\' + $deepRoot)
      $rootVariants += ('\\?\' + (Join-Path (Split-Path -Parent $deepRoot) ('.\deep-staged-verify')))
      $rootVariants += ('\\?\' + $deepRoot + '\.')
    }
    foreach ($rv in $rootVariants) {
      $v = Test-StagedFilesAgainstTrustedManifest -Root $rv -TrustedEntries $stagedFiles
      Assert-True ($null -ne $v -and @($v).Count -eq 2) "deep staged verification failed for root variant '$rv'"
      Assert-True (@(Get-StagedRelativePaths -Root $rv).Count -eq 2) "Get-StagedRelativePaths failed for root variant '$rv'"
    }

    # Tamper leg: manifest mismatch detection still fails closed on deep trees.
    $firstFull = Join-Path $deepRoot ($relPaths[0].Replace('/', [IO.Path]::DirectorySeparatorChar))
    [IO.File]::AppendAllText((Get-ExtendedPath $firstFull), 'tamper')
    $tamperResult = Test-StagedFilesAgainstTrustedManifest -Root $deepRoot -TrustedEntries $stagedFiles
    Assert-True ($null -eq $tamperResult -or ($tamperResult -is [bool] -and -not $tamperResult)) 'tampered deep staged file must fail manifest verification'
    [IO.File]::WriteAllText((Get-ExtendedPath $firstFull), ('payload:' + $relPaths[0]), [Text.Encoding]::UTF8)
    $reVerified = Test-StagedFilesAgainstTrustedManifest -Root $deepRoot -TrustedEntries $stagedFiles
    Assert-True ($null -ne $reVerified -and @($reVerified).Count -eq 2) 'restoring deep staged content must restore verification'

    # Expand-ZipArchiveLongPath materializes deep archive entries through Assert-ChildPath.
    $zipRelFile = 'expanded/node/' + ('z' * 150) + '/deep-entry.js'
    $zipPath = Join-Path $fixtureRoot 'deep-entry.zip'
    # Write the zip entry from a payload string directly so fixture creation
    # itself never hands an unprefixed >MAX_PATH path to ZipFile/WriteAllText.
    # Resolve ZipArchiveMode from the loaded System.IO.Compression assembly.
    # The one-argument [Type]::GetType requires a fully assembly-qualified
    # name and returns $null for a partial qualifier (even when the assembly
    # is loaded), which made [Enum]::Parse throw "Parameter name: enumType"
    # under Windows PowerShell 5.1.
    $zipCompressionAssembly = [AppDomain]::CurrentDomain.GetAssemblies() |
      Where-Object { $_.GetName().Name -eq 'System.IO.Compression' } |
      Select-Object -First 1
    $zipArchiveModeType = $null
    if ($null -ne $zipCompressionAssembly) {
      $zipArchiveModeType = $zipCompressionAssembly.GetType('System.IO.Compression.ZipArchiveMode')
    }
    Assert-True ($zipArchiveModeType -is [type]) 'ZipArchiveMode must resolve from the loaded System.IO.Compression assembly before zip fixtures run'
    $zipCreateMode = [Enum]::Parse($zipArchiveModeType, 'Create')
    $zipArchive = [System.IO.Compression.ZipFile]::Open($zipPath, $zipCreateMode)
    try {
      $zipEntry = $zipArchive.CreateEntry($zipRelFile)
      $zipStream = $zipEntry.Open()
      try {
        $zipBytes = [Text.Encoding]::UTF8.GetBytes('zipped-deep-content')
        $zipStream.Write($zipBytes, 0, $zipBytes.Length)
      } finally { $zipStream.Dispose() }
    } finally { $zipArchive.Dispose() }
    $zipDest = Join-Path $fixtureRoot ('extract-' + ('q' * 140))
    Expand-ZipArchiveLongPath -ZipPath $zipPath -Destination $zipDest
    $extractedFull = Join-Path $zipDest ($zipRelFile.Replace('/', [IO.Path]::DirectorySeparatorChar))
    Assert-True ($extractedFull.Length -gt 260 -and [IO.File]::Exists((Get-ExtendedPath $extractedFull))) 'Expand-ZipArchiveLongPath must materialize deep entry past MAX_PATH'
    Assert-True (([IO.File]::ReadAllText((Get-ExtendedPath $extractedFull))) -ceq 'zipped-deep-content') 'extracted deep entry content mismatch'

    # Cleanup of the deep tree via Remove-TreeLongPath also exercises non-GetFullPath paths.
    Remove-TreeLongPath -Path $deepRoot
    Assert-True (-not [IO.Directory]::Exists((Get-ExtendedPath $deepRoot))) 'deep staged verification root must clean up'
  }

  Invoke-Case 'Remove-TreeLongPath removes pre-existing regular file at root (P3)' {
    $fileRoot = Join-Path $fixtureRoot 'remove-tree-file-root.bin'
    [IO.File]::WriteAllText($fileRoot, 'stale staging root file', [Text.Encoding]::ASCII)
    $roFile = [IO.FileInfo]::new((Get-ExtendedPath $fileRoot))
    $roFile.IsReadOnly = $true
    Remove-TreeLongPath -Path $fileRoot
    Assert-True (-not [IO.File]::Exists((Get-ExtendedPath $fileRoot))) 'Remove-TreeLongPath must remove a read-only regular file at the staging root'
    Remove-TreeLongPath -Path $fileRoot -MissingOk
  }

  Invoke-Case 'Cold Sync-RuntimeReleaseAssets materializes from a >=140-char deep root (P2 #3)' {
    $deepBase = Join-Path $fixtureRoot ('cold-deep-root-' + ('c' * 40))
    $deepRuntimeRoot = Join-Path $deepBase (('runtime-root-segment-' + ('r' * 20)) + '/' + ('sub-' + ('s' * 20)))
    if ($onWindows) { $deepRuntimeRoot = $deepRuntimeRoot.Replace('/', '\') }
    [void][IO.Directory]::CreateDirectory((Get-ReleaseExtendedPath $deepRuntimeRoot))
    $baseLen = (ConvertTo-ReleaseLexicalPath $deepRuntimeRoot).Length
    Assert-True ($baseLen -ge 140) "cold fixture RuntimeRoot must be >=140 chars, got $baseLen"
    $deepCacheRoot = Join-Path $deepBase (('cache-root-segment-' + ('k' * 20)) + '/' + ('sub-' + ('t' * 20)))
    if ($onWindows) { $deepCacheRoot = $deepCacheRoot.Replace('/', '\') }
    [void][IO.Directory]::CreateDirectory((Get-ReleaseExtendedPath $deepCacheRoot))

    $payloadBytes = [Text.Encoding]::ASCII.GetBytes('deep-cold-materialize-payload')
    $relAsset = 'payload/' + ('segment-' + ('m' * 22) + '/') * 3 + 'tool.zip'
    Assert-True ($relAsset.Length -gt 100) 'relative asset path fixture must push target past MAX_PATH'
    $targetFullLen = $baseLen + 1 + $relAsset.Length
    Assert-True ($targetFullLen -gt 260) "materialized target path must exceed MAX_PATH (got $targetFullLen)"
    $entry = [pscustomobject]@{
      path = $relAsset
      bytes = $payloadBytes.Length
      sha256 = (Get-IndependentSha256 $payloadBytes)
      component = 'core'
    }
    $fx = New-SyncFixture -Name 'cold-deep-holder'
    $fx.RuntimeDir = $deepRuntimeRoot
    $fx.CacheDir = $deepCacheRoot
    # Write the manifest through the extended path just like deep payload files.
    $doc = [ordered]@{ schemaVersion = 2; target = 'windows-x86_64'; files = @($entry) }
    $manifestPath = Join-Path $deepRuntimeRoot 'windows-runtime.manifest.json'
    $manifestJson = ($doc | ConvertTo-Json -Depth 6)
    [IO.File]::WriteAllText((Get-ReleaseExtendedPath $manifestPath), $manifestJson, [Text.UTF8Encoding]::new($false))
    $fx.Lock.manifest.sha256 = Get-IndependentSha256 ([IO.File]::ReadAllBytes((Get-ReleaseExtendedPath $manifestPath)))

    $directChild = Get-RuntimeReleaseChildPath -Root $deepRuntimeRoot -Relative $relAsset
    Assert-True ($directChild.Length -eq $targetFullLen -and -not $directChild.StartsWith('\\?\', [StringComparison]::Ordinal)) 'Get-RuntimeReleaseChildPath must return canonical plain deep target'
    if ($onWindows) {
      $extChild = Get-RuntimeReleaseChildPath -Root ('\\?\' + $deepRuntimeRoot) -Relative $relAsset
      Assert-True ($extChild -ceq $directChild) 'extended \\?\\ RuntimeRoot must resolve to the same plain child target'
    }

    $script:coldDeepDownloads = 0
    $coldMock = {
      param($Uri, $Destination, $ExpectedBytes)
      $script:coldDeepDownloads++
      [IO.File]::WriteAllBytes((Get-ReleaseExtendedPath $Destination), $payloadBytes)
    }
    Sync-RuntimeReleaseAssets -RuntimeRoot $deepRuntimeRoot -CacheRoot $deepCacheRoot -Lock $fx.Lock -Commit $fx.Commit -Download $coldMock
    Assert-True ($script:coldDeepDownloads -eq 1) 'cold deep-root sync must download once'
    $targetFull = Join-Path $deepRuntimeRoot $relAsset.Replace('/', [IO.Path]::DirectorySeparatorChar)
    Assert-True (Test-RuntimeReleaseFile -Path $targetFull -Entry $entry) 'cold deep-root materialized target must verify size+sha256'

    # Warm run reuses without download and re-reads the manifest via extended path.
    Sync-RuntimeReleaseAssets -RuntimeRoot $deepRuntimeRoot -CacheRoot $deepCacheRoot -Lock $fx.Lock -Commit $fx.Commit -Download $coldMock
    Assert-True ($script:coldDeepDownloads -eq 1) 'warm deep-root sync must reuse without downloading'
  }

  Invoke-Case 'Symlinked CacheRoot never feeds orphan sweep or touches outside victims (P2 #4)' {
    $outsideDir = Join-Path $fixtureRoot 'symlink-cache-outside-victims'
    [void][IO.Directory]::CreateDirectory($outsideDir)
    $victimHex = Join-Path $outsideDir ('.download-' + ('d' * 32))
    $victimNamed = Join-Path $outsideDir '.download-victim'
    foreach ($vf in @($victimHex, $victimNamed)) {
      [IO.File]::WriteAllText($vf, 'outside-untouched-content', [Text.Encoding]::ASCII)
      [IO.File]::SetLastWriteTimeUtc($vf, [DateTime]::UtcNow.AddDays(-2))
    }

    $linkParent = Join-Path $fixtureRoot 'symlink-cache-links'
    [void][IO.Directory]::CreateDirectory($linkParent)
    $symlinkCache = Join-Path $linkParent 'cache-root-link'
    try {
      New-Item -ItemType SymbolicLink -Path $symlinkCache -Target $outsideDir -ErrorAction Stop | Out-Null
    } catch {
      if ($onWindows) {
        # Windows runners without Developer Mode allow junctions without symlink privilege.
        New-Item -ItemType Junction -Path $symlinkCache -Target $outsideDir -ErrorAction Stop | Out-Null
      } else {
        throw
      }
    }
    try {
      $fx = New-SyncFixture -Name 'symlink-cache-holder'
      $payloadBytes = [Text.Encoding]::ASCII.GetBytes('symlink-cache-payload')
      $entry = [pscustomobject]@{
        path = 'payload/symlink-tool.zip'
        bytes = $payloadBytes.Length
        sha256 = (Get-IndependentSha256 $payloadBytes)
        component = 'core'
      }
      Set-SyncManifest -Fixture $fx -Files @($entry)
      $msg = ''
      try {
        Sync-RuntimeReleaseAssets -RuntimeRoot $fx.RuntimeDir -CacheRoot $symlinkCache -Lock $fx.Lock -Commit $fx.Commit -Download {
          param($u, $d, $b) throw 'downloader must never run for a reparse-point cache root'
        }
      } catch { $msg = Get-BaseErrorText $_ }
      Assert-True ($msg -match 'reparse points') "symlinked CacheRoot must be rejected with reparse-point error, got: '$msg'"
      foreach ($vf in @($victimHex, $victimNamed)) {
        Assert-True ([IO.File]::Exists((Get-ReleaseExtendedPath $vf))) "outside victim file must survive symlinked CacheRoot sweep: $vf"
        Assert-True (([IO.File]::ReadAllText((Get-ReleaseExtendedPath $vf))) -ceq 'outside-untouched-content') "outside victim content must be unchanged: $vf"
      }
      Assert-True (-not [IO.File]::Exists((Get-ReleaseExtendedPath (Join-Path $fx.RuntimeDir $entry.path)))) 'target payload must not materialize into rejected cache root'
    } finally {
      if ([IO.Directory]::Exists((Get-ReleaseExtendedPath $symlinkCache))) {
        [IO.Directory]::Delete((Get-ReleaseExtendedPath $symlinkCache), $false)
      }
    }
  }

} finally {
  try {
    Remove-TreeLongPath -Path $fixtureRoot -MissingOk
  } catch {
    Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
  }
}

if ($script:failedCases.Count -gt 0) {
  foreach ($failure in $script:failedCases) {
    Write-Host "FAIL: $failure"
  }
  throw "Windows runtime release behavior failed: $($script:failedCases.Count) case(s) failed, $($script:passedCount) passed"
}

Write-Host ("Windows runtime release behavior: ok ({0} cases passed)" -f $script:passedCount)
