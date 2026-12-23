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

  Invoke-Case 'Sync-RuntimeReleaseAssets happy path, short temp names, and 24h orphan sweep' {
    $fx = New-SyncFixture -Name 'sync-happy'
    [void][System.IO.Directory]::CreateDirectory($fx.CacheDir)
    $orphanFile = Join-Path $fx.CacheDir '.download-stale-orphan'
    $freshFile = Join-Path $fx.CacheDir '.download-fresh-temp'
    $decoyDir = Join-Path $fx.CacheDir '.download-directory'
    [System.IO.File]::WriteAllText($orphanFile, 'stale')
    [System.IO.File]::WriteAllText($freshFile, 'fresh')
    [void][System.IO.Directory]::CreateDirectory($decoyDir)
    $decoyInner = Join-Path $decoyDir 'keep.bin'
    [System.IO.File]::WriteAllText($decoyInner, 'keep')
    [System.IO.File]::SetLastWriteTimeUtc($orphanFile, [DateTime]::UtcNow.AddDays(-2))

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
  # on Windows, works identically on macOS and Linux.
  $portProbe = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
  $portProbe.Start()
  $loopPort = $portProbe.LocalEndpoint.Port
  $portProbe.Stop()

  $loopListener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $loopPort)
  $loopListener.Start()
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
    try { [void]$loopbackServer.PowerShell.EndInvoke($loopbackServer.Handle) } catch { }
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
