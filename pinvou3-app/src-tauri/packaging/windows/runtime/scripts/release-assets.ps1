# Release transport for the immutable manifest selected by the parent gitlink.
# No credentials, latest-release lookup, or Git LFS downloads are used here.
function Assert-RuntimeReleaseUri {
  param([Uri]$Uri)
  if ($Uri.Scheme -cne 'https' -or -not $Uri.IsDefaultPort -or
      $Uri.UserInfo -or $Uri.Host -notin @('github.com', 'release-assets.githubusercontent.com', 'objects.githubusercontent.com', 'github-releases.githubusercontent.com')) {
    throw 'Windows runtime downloads require an approved GitHub HTTPS endpoint.'
  }
}

function Get-RuntimeReleaseProxy {
  param([System.Collections.IDictionary]$Environment = [Environment]::GetEnvironmentVariables())
  $setting = [string]$Environment['HTTPS_PROXY']
  if (-not $setting) { $setting = [string]$Environment['https_proxy'] }
  if (-not $setting) { return $null }
  $uri = $null
  if (-not [Uri]::TryCreate($setting, [UriKind]::Absolute, [ref]$uri) -or $uri.Scheme -notin @('http', 'https')) {
    throw 'Windows runtime HTTPS_PROXY must specify an HTTP(S) proxy.'
  }
  $address = [UriBuilder]::new($uri)
  $address.UserName = ''; $address.Password = ''
  $proxy = [Net.WebProxy]::new($address.Uri)
  if ($uri.UserInfo) {
    $parts = $uri.UserInfo.Split(':', 2)
    try {
      $name = [Uri]::UnescapeDataString($parts[0])
      $secret = if ($parts.Count -gt 1) { [Uri]::UnescapeDataString($parts[1]) } else { '' }
    } catch {
      # A malformed percent-escape throws mid-decode; keep the raw value out
      # of the failure text and name the fix instead.
      throw 'Windows runtime HTTPS_PROXY userinfo contains an invalid percent-escape.'
    }
    $proxy.Credentials = [Net.NetworkCredential]::new($name, $secret)
  }
  # @() guarantees a non-null empty collection: the builder emits nothing
  # for an absent/empty/all-ignored NO_PROXY, and the bare pipeline
  # expression collapses that to $null, which WebProxy.BypassList rejects
  # on the shipped Framework host.
  $bypass = @(Get-RuntimeReleaseBypassPatterns -Environment $Environment)
  $proxy.BypassList = [string[]]$bypass
  return $proxy
}

function Get-RuntimeReleaseBypassPatterns {
  # The NO_PROXY bypass patterns are evaluated independently of HTTPS_PROXY:
  # an operator who configured only NO_PROXY still asked those hosts to
  # connect directly -- a matching hop must bypass the Windows default proxy
  # even when no explicit proxy override exists, while an unmatched hop keeps
  # the system default.
  param([System.Collections.IDictionary]$Environment = [Environment]::GetEnvironmentVariables())
  $noProxy = [string]$Environment['NO_PROXY']
  if (-not $noProxy) { $noProxy = [string]$Environment['no_proxy'] }
  $bypass = @()
  foreach ($value in $noProxy.Split(',')) {
    $entry = $value.Trim()
    if (-not $entry) { continue }
    if ($entry -eq '*') { $bypass += '.*'; continue }
    # NO_PROXY entries may carry a scheme prefix ("https://host"); strip it so
    # such entries still bypass, matching what the Git/Node transports accept.
    # The scheme class must be quantified, or only two-character schemes match
    # and "https://host" falls through to the ignored-entry warning below.
    # Strip into $bare and keep $entry raw, so the ignored-entry warning shows
    # the literal text the operator configured instead of the stripped rest.
    $bare = $entry -replace '^[A-Za-z][A-Za-z0-9+.-]+://', ''
    if ($bare -match '^(?<host>\*?\.?[A-Za-z0-9_.-]+)(?::(?<port>[0-9]+))?$') {
      $hostName = $Matches['host'].TrimStart('*', '.')
      $scheme = 'https?://'
      $port = '(?::[0-9]+)?'
      if ($Matches['port']) {
        # The port class in the entry regex is unbounded, so a garbage entry
        # like host:99999999999 must fall to the ignored-entry warning below
        # rather than overflow the integer cast and abort the whole sync.
        $number = 0
        if (-not [int]::TryParse($Matches['port'], [ref]$number) -or $number -gt 65535) {
          Write-Host "NO_PROXY entry '$entry' was ignored: unsupported format for the Windows runtime bypass list."
          continue
        }
        if ($number -eq 443) { $scheme = 'https://'; $port = '(?::443)?' }
        elseif ($number -eq 80) { $scheme = 'http://'; $port = '(?::80)?' }
        else { $port = ':' + [Regex]::Escape($Matches['port']) }
      }
      # Every shipped .NET generation (Framework, Core, modern) builds the
      # System.Net.WebProxy bypass match string as "<scheme>://<host>[:port]"
      # with no path, so a bare-authority $ anchor would already match on all
      # of them. Keep the unanchored (?:/|$) tail anyway as belt-and-braces:
      # it also matches should a future runtime ever match the full request
      # URI, at no cost today.
      $bypass += '^' + $scheme + '(?:[^/:]+\.)*' + [Regex]::Escape($hostName) + $port + '(?:/|$)'
    } else {
      # Report instead of silently proxying an entry the operator asked to
      # bypass (bare IPv6 literals are not supported by this bypass list).
      Write-Host "NO_PROXY entry '$entry' was ignored: unsupported format for the Windows runtime bypass list."
    }
  }
  return $bypass
}

function Test-RuntimeReleaseProxyBypass {
  # Manual-tunnel and HttpClient-branch bypass semantics: the request
  # authority "<scheme>://<host>[:<port>]" (port omitted on the scheme
  # default) is matched against the NO_PROXY bypass patterns (built by
  # Get-RuntimeReleaseBypassPatterns). A matched pattern (or the '*'
  # catch-all) means the target connects directly and never sees a proxy --
  # configured or system default.
  param([string[]]$Patterns, [Uri]$Uri)
  $authority = '{0}://{1}' -f $Uri.Scheme, $Uri.Host
  if (-not $Uri.IsDefaultPort) { $authority += ':' + $Uri.Port }
  foreach ($pattern in @($Patterns)) {
    if ($null -eq $pattern -or -not $pattern) { continue }
    if ($authority -match $pattern) { return $true }
  }
  return $false
}

function New-RuntimeReleaseHttpClient {
  # The proxy is resolved once per download and handed in, so the redirect
  # loop can re-evaluate the bypass list per hop. Three modes: -Proxy set rides
  # the explicit WebProxy; -Direct marks an explicit NO_PROXY bypass and must
  # turn UseProxy OFF -- Proxy=$null alone leaves the handler's default
  # UseProxy=$true, which hands the hop to the process/system default proxy;
  # with no environment override at all neither switch is set and the handler
  # keeps its system defaults.
  param(
    $Proxy,
    [switch]$Direct
  )
  Add-Type -AssemblyName System.Net.Http
  $handler = New-Object System.Net.Http.HttpClientHandler
  $handler.AllowAutoRedirect = $false
  # .NET Framework does not consume HTTPS_PROXY automatically, unlike the
  # existing Git/Node download tools. Preserve the Runner's explicit routing.
  if ($Direct) {
    $handler.UseProxy = $false
  } elseif ($null -ne $Proxy) {
    $handler.Proxy = $Proxy; $handler.UseProxy = $true
  }
  $client = New-Object System.Net.Http.HttpClient($handler)
  # Single-attempt, no resume: each redirect hop and its body copy share one
  # 10-minute budget (Write-RuntimeReleaseDownload's $deadline), and any
  # transient drop restarts only that file -- completed files stay in the
  # sha256-keyed cache. Current asset sizes need ~100 KB/s; revisit with a
  # Range-resume design before an asset class approaches the 2 GiB cap
  # (2 GiB over 10 minutes needs ~29 Mbps sustained).
  $client.Timeout = [TimeSpan]::FromMinutes(10)
  $client.DefaultRequestHeaders.UserAgent.ParseAdd('pinvou-windows-runtime/1')
  # HttpClient owns the handler and releases it when the caller disposes it.
  return $client
}

# Manual CONNECT tunnel is only for https-scheme proxies on .NET Framework
# (Windows PowerShell 5.1): ServicePointManager there rejects https proxies.
# pwsh 6+ HttpClient handles https:// proxies (and non-Basic proxy auth) natively.
function Test-RuntimeReleaseUseTunnel {
  param($Proxy, [bool]$Bypassed, [int]$PSMajorVersion = $PSVersionTable.PSVersion.Major)
  return ($null -ne $Proxy -and -not $bypassed -and [string]$Proxy.Address.Scheme -ceq 'https' -and $PSMajorVersion -lt 6)
}

# Extended-length path for \\?\ device I/O; idempotent. Non-Windows absolute
# paths and relative paths pass through unchanged for cross-platform pwsh tests.
function Get-ReleaseExtendedPath {
  param([string]$Path)
  if ([string]::IsNullOrWhiteSpace($Path)) {
    throw 'Cannot build an extended path from an empty value'
  }
  if ($Path.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
    return $Path.Replace('/', '\')
  }
  if ($Path.StartsWith('\\', [StringComparison]::Ordinal)) {
    return '\\?\UNC\' + $Path.Substring(2).Replace('/', '\')
  }
  if ($Path -match '^[A-Za-z]:[\\/]') {
    return '\\?\' + $Path.Replace('/', '\')
  }
  return $Path
}

# FileStream-based SHA-256 over the extended path: Get-FileHash resolves through
# the PowerShell provider and fails past MAX_PATH on deep cache/target paths.
function Get-ReleaseSha256 {
  param([string]$Path)
  $stream = [IO.File]::OpenRead((Get-ReleaseExtendedPath $Path))
  $sha256 = [Security.Cryptography.SHA256]::Create()
  try {
    return ([BitConverter]::ToString($sha256.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
  } finally {
    $stream.Dispose()
    $sha256.Dispose()
  }
}

function Write-RuntimeReleaseDownload {
  param([Uri]$Uri, [string]$Destination, [long]$ExpectedBytes)
  if ($ExpectedBytes -le 0 -or $ExpectedBytes -ge 2GB) { throw 'Invalid locked runtime asset size.' }
  if (-not ('Pinvou.RuntimeRelease.Body' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'RuntimeReleaseBody.cs')
  }
  if (-not ('Pinvou.RuntimeRelease.Tunnel' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'RuntimeReleaseTunnel.cs')
  }
  $proxy = Get-RuntimeReleaseProxy
  # NO_PROXY is evaluated independently of HTTPS_PROXY: an operator who
  # configured only NO_PROXY still asked those hosts to connect directly, so
  # a matching hop bypasses the Windows default proxy too. Unmatched hops keep
  # whatever the system default provides.
  $bypassPatterns = Get-RuntimeReleaseBypassPatterns
  $previousTls = [Net.ServicePointManager]::SecurityProtocol
  [Net.ServicePointManager]::SecurityProtocol = $previousTls -bor [Net.SecurityProtocolType]::Tls12
  try {
    for ($redirect = 0; $redirect -le 5; $redirect++) {
      Assert-RuntimeReleaseUri -Uri $Uri
      # Preserve the existing per-hop budget, extending it through the body.
      $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromMinutes(10))
      # The transport is re-selected on every hop: a redirect may move the
      # target between hosts whose NO_PROXY verdicts differ, and the tunnel
      # branch itself exists because a TLS-to-proxy HTTPS_PROXY address fails
      # at request time on the HttpClient branch (.NET Framework hosts).
      $bypassed = Test-RuntimeReleaseProxyBypass -Patterns $bypassPatterns -Uri $Uri
      $tunnel = $null
      $response = $null
      $client = $null
      $status = $null
      try {
        if (Test-RuntimeReleaseUseTunnel -Proxy $proxy -Bypassed $bypassed) {
          $tunnel = Connect-RuntimeReleaseTunnel -Proxy $proxy -Target $Uri -Cancellation $deadline.Token
          $status = $tunnel.SendRequest($Uri, 'pinvou-windows-runtime/1', $deadline.Token)
        } else {
          $client = New-RuntimeReleaseHttpClient -Proxy $(if ($null -ne $proxy -and -not $bypassed) { $proxy } else { $null }) -Direct:($bypassed)
          $response = $client.GetAsync($Uri, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $deadline.Token).GetAwaiter().GetResult()
          $status = [int]$response.StatusCode
        }
        if ($status -in @(301, 302, 303, 307, 308)) {
          # On .NET Framework Uri.ToString() uses V1ToStringUnescape and turns
          # percent-encoded SAS bytes (%2B, %3D, %3B) into literal +, =, ; which
          # Azure SAS decodes differently (HTTP 403). Keep OriginalString escapes.
          $location = if ($null -ne $tunnel) { [string]$tunnel.Headers['Location'] } else { $response.Headers.Location.OriginalString }
          if (-not $location) { throw 'Runtime asset redirect has no location.' }
          $Uri = [Uri]::new($Uri, $location)
          continue
        }
        if ($status -ne 200) { throw "Runtime Release download failed with HTTP $status for $($Uri.GetLeftPart([UriPartial]::Path))." }
        $length = if ($null -ne $tunnel) { $tunnel.ContentLength } else { $response.Content.Headers.ContentLength }
        if ($null -ne $length -and $length -ne $ExpectedBytes) { throw 'Runtime Release Content-Length differs from the locked size.' }
        $body = $null
        if ($null -ne $tunnel) {
          $body = $tunnel.BodyStream
        } else {
          $pendingStream = $response.Content.ReadAsStreamAsync()
          $pendingStream.Wait($deadline.Token)
          $body = $pendingStream.GetAwaiter().GetResult()
        }
        $output = $null
        $openedOutput = $false
        try {
          try {
            $output = [IO.File]::Open((Get-ReleaseExtendedPath $Destination), [IO.FileMode]::CreateNew)
            $openedOutput = $true
            [Pinvou.RuntimeRelease.Body]::Copy($body, $output, $ExpectedBytes, $deadline.Token)
          } finally {
            # Dispose the handle BEFORE any partial-file delete in catch.
            if ($null -ne $output) { $output.Dispose() }
            # The tunnel owns and disposes its stream in the hop's finally.
            if ($null -eq $tunnel -and $null -ne $body) { $body.Dispose() }
          }
        } catch {
          # Never leave a partial body behind for a later size check; keep the
          # original exception unmasked even if cleanup fails.
          if ($openedOutput) {
            try { [IO.File]::Delete((Get-ReleaseExtendedPath $Destination)) } catch { }
          }
          throw
        }
        return
      } finally {
        if ($null -ne $tunnel) { $tunnel.Dispose() }
        if ($null -ne $response) { $response.Dispose() }
        if ($null -ne $client) { $client.Dispose() }
        $deadline.Dispose()
      }
    }
    throw 'Too many redirects downloading the pinned runtime Release asset.'
  } finally {
    [Net.ServicePointManager]::SecurityProtocol = $previousTls
  }
}

function Connect-RuntimeReleaseTunnel {
  # Bridges the resolved proxy to the TLS-to-proxy CONNECT tunnel. .NET
  # Framework's ServicePointManager rejects https-scheme proxies outright
  # ("does not support proxies with the https scheme"), so a hop whose proxy
  # address is https cannot ride the HttpClient branch; this wrapper carries
  # the proxy endpoint and its decoded Basic credentials into
  # Pinvou.RuntimeRelease.Tunnel. The shipped path passes no certificate
  # validation callbacks: the proxy and target certificates are validated by
  # the SslStream defaults (chain + name) exactly like the HttpClient branch.
  # The callback parameters exist only for the transport behavior fixture,
  # which must trust its own throwaway certificate.
  param(
    $Proxy, [Uri]$Target, $Cancellation,
    $ProxyCertificateValidation = $null,
    $TargetCertificateValidation = $null
  )
  if (-not ('Pinvou.RuntimeRelease.Tunnel' -as [type])) {
    Add-Type -Path (Join-Path $PSScriptRoot 'RuntimeReleaseTunnel.cs')
  }
  $credentials = $Proxy.Credentials -as [Net.NetworkCredential]
  $userName = $null
  $secret = $null
  if ($null -ne $credentials) { $userName = $credentials.UserName; $secret = $credentials.Password }
  $targetPort = if ($Target.IsDefaultPort) {
    if ([string]$Target.Scheme -ceq 'https') { 443 } else { 80 }
  } else {
    $Target.Port
  }
  return [Pinvou.RuntimeRelease.Tunnel]::Connect(
    # DnsSafeHost strips the brackets an IPv6 literal carries in a Uri; the
    # TcpClient connect and the SNI name need the bare host, while the CONNECT
    # authority and the inner GET's Host header re-bracket/spec-keep it inside
    # the tunnel.
    [string]$Proxy.Address.DnsSafeHost, [int]$Proxy.Address.Port,
    [string]$Target.DnsSafeHost, [int]$targetPort,
    $userName, $secret, $Cancellation,
    $ProxyCertificateValidation, $TargetCertificateValidation)
}

# Pure lexical absolute-path normalization without Path.GetFullPath: on Windows
# PowerShell 5.1 GetFullPath (and unprefixed GetDirectoryName) runs through
# MAX_PATH-bounded Framework normalization and throws past 260 chars. Strip a
# leading \\?\ prefix by shape (UNC-safe), anchor relative roots on the current
# directory, and fold '.'/'..' segments in string space. Returns plain form.
function ConvertTo-ReleaseLexicalPath {
  param(
    [string]$Path,
    [bool]$WindowsStyle = ([IO.Path]::DirectorySeparatorChar -eq '\' -or $Path.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase) -or $Path -match '^[A-Za-z]:[\\/]')
  )
  if ([string]::IsNullOrWhiteSpace($Path)) {
    throw 'Cannot normalize an empty path'
  }
  $sep = if ($WindowsStyle) { '\' } else { '/' }
  $plain = $Path
  if ($plain.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) {
    $plain = '\\' + $plain.Substring(8)
  } elseif ($plain.StartsWith('\\?\', [StringComparison]::OrdinalIgnoreCase)) {
    $plain = $plain.Substring(4)
  }
  if ($WindowsStyle) { $plain = $plain.Replace('/', '\') }

  $prefix = ''
  $rest = $plain
  if ($WindowsStyle) {
    if ($plain.StartsWith('\\', [StringComparison]::Ordinal)) {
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
      if ($plain.StartsWith('\', [StringComparison]::Ordinal)) {
        $plain = [IO.Path]::GetPathRoot($plainCwd) + $plain.TrimStart('\')
      } else {
        $plain = $plainCwd + '\' + $plain
      }
      return (ConvertTo-ReleaseLexicalPath -Path $plain -WindowsStyle $true)
    }
  } else {
    if ($plain.StartsWith('/', [StringComparison]::Ordinal)) {
      $prefix = '/'
      $rest = $plain.TrimStart('/')
    } else {
      return (ConvertTo-ReleaseLexicalPath -Path (([Environment]::CurrentDirectory).TrimEnd('/') + '/' + $plain) -WindowsStyle $false)
    }
  }

  $segments = [System.Collections.Generic.List[string]]::new()
  foreach ($segment in $rest.Split([char[]]@($sep), [StringSplitOptions]::None)) {
    if ($segment -eq '' -or $segment -eq '.') { continue }
    if ($segment -eq '..') {
      if ($segments.Count -gt 0) { $segments.RemoveAt($segments.Count - 1) }
      continue
    }
    $segments.Add($segment)
  }
  if ($segments.Count -eq 0) {
    if ($prefix.Length -gt 1 -and $prefix.EndsWith($sep, [StringComparison]::Ordinal) -and -not $prefix.EndsWith(':\', [StringComparison]::Ordinal)) {
      return $prefix.TrimEnd($sep)
    }
    return $prefix
  }
  return $prefix + ($segments -join $sep)
}

# Plain parent directory of an absolute path without unprefixed GetDirectoryName
# or Split-Path provider normalization on deep >MAX_PATH paths.
function Get-ReleasePlainParentPath {
  param([string]$Path)
  $sep = [IO.Path]::DirectorySeparatorChar
  $index = $Path.LastIndexOf($sep)
  if ($index -lt 0) { return '' }
  if ($index -eq 0) { return [string]$sep }
  if ($index -eq 2 -and $Path -match '^[A-Za-z]:') { return $Path.Substring(0, 3) }
  return $Path.Substring(0, $index)
}

function Get-RuntimeReleaseChildPath {
  param([string]$Root, [string]$Relative)
  if ($Relative -cnotmatch '^[A-Za-z0-9_-][A-Za-z0-9_./-]*$' -or
      @($Relative.Split('/') | Where-Object { $_ -in @('', '.', '..') }).Count -gt 0) {
    throw 'Invalid path in the pinned Windows runtime manifest.'
  }
  # $Relative is already segment-validated (no '.'/'..'/empty segments), so
  # lexical $base + relative joining is canonical and never runs unprefixed
  # GetFullPath on a >MAX_PATH root on Windows PowerShell 5.1.
  $base = (ConvertTo-ReleaseLexicalPath $Root).TrimEnd('\', '/')
  if ($base -match '^[A-Za-z]:$') { $base = $base + '\' }
  $sep = [IO.Path]::DirectorySeparatorChar
  $basePrefix = $base.TrimEnd('\', '/') + $sep
  $target = $base.TrimEnd('\', '/') + $sep + $Relative.Replace('/', $sep)
  if (-not $target.StartsWith($basePrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Windows runtime payload must remain inside its owned directory.'
  }
  $current = $target
  while ($current.Length -ge $base.Length) {
    $ext = Get-ReleaseExtendedPath $current
    if ([IO.File]::Exists($ext) -or [IO.Directory]::Exists($ext)) {
      $info = if ([IO.Directory]::Exists($ext)) { [IO.DirectoryInfo]::new($ext) } else { [IO.FileInfo]::new($ext) }
      if (($info.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'Windows runtime payload/cache paths must not contain reparse points.'
      }
    }
    if ($current.Length -le $base.Length) { break }
    $parent = Get-ReleasePlainParentPath $current
    if ([string]::IsNullOrEmpty($parent)) { break }
    $current = $parent
  }
  return $target
}

function Test-RuntimeReleaseFile {
  param([string]$Path, $Entry)
  $extended = Get-ReleaseExtendedPath $Path
  if (-not [IO.File]::Exists($extended)) { return $false }
  try {
    if ([long]([IO.FileInfo]::new($extended)).Length -ne [long]$Entry.bytes) { return $false }
    return (Get-ReleaseSha256 -Path $Path) -ceq [string]$Entry.sha256
  } catch {
    return $false
  }
}

function Move-RuntimeReleaseFile {
  param([string]$Temporary, [string]$Destination)
  $sourceExt = Get-ReleaseExtendedPath $Temporary
  $destExt = Get-ReleaseExtendedPath $Destination
  if ([IO.File]::Exists($destExt)) {
    [IO.File]::Replace($sourceExt, $destExt, [NullString]::Value)
  } else {
    [IO.File]::Move($sourceExt, $destExt)
  }
}

function Assert-RuntimeReleaseLockIdentity {
  # Shared lock identity gate: the init entry point runs it BEFORE any
  # submodule checkout/update mutation, and the sync loop re-runs it before
  # any network request, so a lock that disagrees with the gitlink or names a
  # non-GitHub source fails before either side mutates or fetches anything.
  param($Lock, [string]$Commit)
  if ($Commit -cnotmatch '^[a-f0-9]{40}$' -or [string]$Lock.source.commit -cne $Commit -or
      [string]$Lock.source.url -cnotmatch '^https://github\.com/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)\.git$') {
    throw 'Runtime Release must be bound to the locked GitHub repository and gitlink.'
  }
  # Capture the repository slug immediately: the manifest gate below runs
  # another -cnotmatch whose (group-less) match would overwrite $Matches.
  $repository = $Matches[1]
  if ([string]$Lock.manifest.path -cne 'windows-runtime.manifest.json' -or
      [string]$Lock.manifest.sha256 -cnotmatch '^[a-f0-9]{64}$') {
    throw 'Invalid locked Windows runtime manifest identity.'
  }
  return $repository
}

function Remove-StaleMaterializeTemps {
  # Sweep orphaned .materialize-<guidN> temps left by hard-killed syncs. Only
  # strict lowercase-N GUID names older than the 24h safety cutoff qualify;
  # reparse-point entries (and reparse links inside a stale temp directory)
  # are never followed so targets outside the verified parent stay intact.
  param([string]$ParentDirectory, [DateTime]$CutoffUtc = [DateTime]::UtcNow.AddHours(-24))
  try {
    $parentExt = Get-ReleaseExtendedPath $ParentDirectory
    if (-not [IO.Directory]::Exists($parentExt)) { return }
    if (([IO.DirectoryInfo]::new($parentExt).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { return }
    foreach ($entry in [IO.Directory]::EnumerateFileSystemEntries($parentExt, '*', [IO.SearchOption]::TopDirectoryOnly)) {
      try {
        $leaf = [IO.Path]::GetFileName($entry)
        if ($leaf -cnotmatch '^\.materialize-[0-9a-f]{32}$') { continue }
        $isDir = [IO.Directory]::Exists($entry)
        $info = if ($isDir) { [IO.DirectoryInfo]::new($entry) } else { [IO.FileInfo]::new($entry) }
        if (($info.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { continue }
        if ($info.LastWriteTimeUtc -ge $CutoffUtc) { continue }
        if (-not $isDir) {
          if ($info.IsReadOnly) { $info.IsReadOnly = $false }
          [IO.File]::Delete((Get-ReleaseExtendedPath $entry))
          continue
        }
        $dirs = [System.Collections.Generic.List[string]]::new()
        $stack = [System.Collections.Generic.Stack[string]]::new()
        $stack.Push((Get-ReleaseExtendedPath $entry))
        while ($stack.Count -gt 0) {
          $current = $stack.Pop()
          $dirs.Add($current)
          foreach ($childDir in [IO.Directory]::EnumerateDirectories($current, '*', [IO.SearchOption]::TopDirectoryOnly)) {
            try {
              if (([IO.DirectoryInfo]::new($childDir).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                [IO.Directory]::Delete($childDir, $false)
              } else {
                $stack.Push($childDir)
              }
            } catch { }
          }
          foreach ($childFile in [IO.Directory]::EnumerateFiles($current, '*', [IO.SearchOption]::TopDirectoryOnly)) {
            try {
              $fileInfo = [IO.FileInfo]::new($childFile)
              if ($fileInfo.IsReadOnly) { $fileInfo.IsReadOnly = $false }
              [IO.File]::Delete($childFile)
            } catch { }
          }
        }
        foreach ($dirPath in ($dirs | Sort-Object { $_.Length } -Descending)) {
          try {
            $di = [IO.DirectoryInfo]::new($dirPath)
            if ($di.Attributes -band [IO.FileAttributes]::ReadOnly) { $di.Attributes = $di.Attributes -band (-bnot [IO.FileAttributes]::ReadOnly) }
            [IO.Directory]::Delete($dirPath, $false)
          } catch { }
        }
      } catch { }
    }
  } catch { }
}

function Sync-RuntimeReleaseAssets {
  param(
    [string]$RuntimeRoot, [string]$CacheRoot, $Lock, [string]$Commit,
    [switch]$OnnxOnly, [switch]$ForceDownload,
    # Test seam only: a custom downloader skips the host allowlist by design;
    # integrity stays fail-closed because every fetched byte is size+SHA-256
    # re-verified before it enters the cache or the payload tree.
    [scriptblock]$Download = { param($Uri, $Destination, $ExpectedBytes) Write-RuntimeReleaseDownload -Uri $Uri -Destination $Destination -ExpectedBytes $ExpectedBytes }
  )
  $repository = Assert-RuntimeReleaseLockIdentity -Lock $Lock -Commit $Commit
  # Crash-orphan sweep: prior interrupted runs can leave short-named temp
  # downloads behind; only unlink plain files >24h old at this one level.
  # Check $CacheRoot itself for ReparsePoint BEFORE enumerating: enumerating a
  # symlinked/junction cache root would otherwise delete external files before
  # Get-RuntimeReleaseChildPath rejects the cache root later.
  try {
    $cacheRootExt = Get-ReleaseExtendedPath $CacheRoot
    if ([IO.Directory]::Exists($cacheRootExt) -and
        ([IO.DirectoryInfo]::new($cacheRootExt).Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
      $cutoff = [DateTime]::UtcNow.AddHours(-24)
      foreach ($orphan in [IO.Directory]::EnumerateFiles($cacheRootExt, '.download-*', [IO.SearchOption]::TopDirectoryOnly)) {
        try {
          $leaf = [IO.Path]::GetFileName($orphan)
          if ($leaf -cnotmatch '^\.download-[0-9a-f]{32}$') { continue }
          $orphanInfo = [IO.FileInfo]::new($orphan)
          if (($orphanInfo.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { continue }
          if ($orphanInfo.LastWriteTimeUtc -lt $cutoff) { [IO.File]::Delete((Get-ReleaseExtendedPath $orphan)) }
        } catch { }
      }
    }
  } catch { }
  $manifestPath = Get-RuntimeReleaseChildPath -Root $RuntimeRoot -Relative 'windows-runtime.manifest.json'
  if (-not [IO.File]::Exists((Get-ReleaseExtendedPath $manifestPath)) -or
      (Get-ReleaseSha256 -Path $manifestPath) -cne [string]$Lock.manifest.sha256) {
    throw 'Runtime manifest SHA256 differs from the parent lock; no assets were downloaded.'
  }
  $manifestJson = [IO.File]::ReadAllText((Get-ReleaseExtendedPath $manifestPath), [System.Text.Encoding]::UTF8)
  try {
    $manifest = $manifestJson | ConvertFrom-Json
  } catch {
    throw "Windows runtime manifest could not be parsed ($($_.Exception.Message))."
  }
  if ([int]$manifest.schemaVersion -ne 2 -or [string]$manifest.target -cne 'windows-x86_64' -or @($manifest.files).Count -eq 0) {
    throw 'Unsupported runtime Release manifest.'
  }
  $names = @{}
  $entries = @($manifest.files)
  # Validate the entire file set before any network request or payload mutation.
  $deviceNames = @('CON', 'PRN', 'AUX', 'NUL') + @(1..9 | ForEach-Object { 'COM' + $_; 'LPT' + $_ })
  foreach ($entry in $entries) {
    if ([string]$entry.path -cnotmatch '^payload/' -or [string]$entry.sha256 -cnotmatch '^[a-f0-9]{64}$' -or
        [long]$entry.bytes -le 0 -or [long]$entry.bytes -ge 2GB) {
      throw 'Invalid runtime Release payload identity.'
    }
    $null = Get-RuntimeReleaseChildPath -Root $RuntimeRoot -Relative ([string]$entry.path)
    foreach ($segment in ([string]$entry.path).Split('/')) {
      $deviceBase = $segment.Split('.')[0].ToUpperInvariant()
      if ($segment.EndsWith('.') -or $segment.EndsWith(' ') -or ($deviceNames -ccontains $deviceBase)) {
        throw 'Invalid runtime Release payload identity.'
      }
    }
    $name = [IO.Path]::GetFileName([string]$entry.path)
    if ($names.ContainsKey($name)) { throw 'Runtime Release asset names must be unique.' }
    $names[$name] = $true
  }
  for ($i = 0; $i -lt $entries.Count; $i++) {
    $pathI = ([string]$entries[$i].path).TrimEnd('/')
    for ($j = 0; $j -lt $entries.Count; $j++) {
      if ($i -eq $j) { continue }
      if (([string]$entries[$j].path).StartsWith($pathI + '/', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Runtime Release asset paths must not overlap as file and directory.'
      }
    }
  }
  if ($OnnxOnly) {
    # Keep this selector in sync with the staging consumer: resolve-runtime's
    # Get-VerifiedOnnxManifest selects the ONNX archive by the path glob
    # "*/onnxruntime-win-x64-*-runtime.zip" instead of the component tag. A
    # manifest satisfying one selector but not the other passes init and then
    # fails staging with a confusing error.
    $entries = @($entries | Where-Object { [string]$_.component -ceq 'onnxruntime' })
    if ($entries.Count -ne 1) { throw 'The runtime manifest must declare exactly one ONNX asset.' }
  }
  $tag = 'runtime-' + $Commit
  # Bounded hygiene sweep in each entry's verified target parent; runs on warm
  # cache hits too so orphans are cleaned even when nothing is downloaded.
  $sweptParents = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
  foreach ($entry in $entries) {
    $sweepTarget = Get-RuntimeReleaseChildPath -Root $RuntimeRoot -Relative ([string]$entry.path)
    $sweepParent = Get-ReleasePlainParentPath $sweepTarget
    if ($sweptParents.Add($sweepParent)) {
      Remove-StaleMaterializeTemps -ParentDirectory $sweepParent
    }
  }
  foreach ($entry in $entries) {
    $target = Get-RuntimeReleaseChildPath -Root $RuntimeRoot -Relative ([string]$entry.path)
    $name = [IO.Path]::GetFileName([string]$entry.path)
    if (-not $ForceDownload -and (Test-RuntimeReleaseFile -Path $target -Entry $entry)) { continue }
    $cached = Get-RuntimeReleaseChildPath -Root $CacheRoot -Relative ([string]$entry.sha256)
    [void][IO.Directory]::CreateDirectory((Get-ReleaseExtendedPath $CacheRoot))
    if ($ForceDownload -or -not (Test-RuntimeReleaseFile -Path $cached -Entry $entry)) {
      # Short temp leaf names in the target directory avoid MAX_PATH and keep
      # atomic replace on the same volume; .download-* matches the orphan sweep.
      $temporary = Join-Path $CacheRoot ('.download-' + [Guid]::NewGuid().ToString('N'))
      try {
        $uri = [Uri]("https://github.com/$repository/releases/download/$tag/$name")
        try {
          & $Download $uri $temporary ([long]$entry.bytes)
        } catch {
          # Name the asset: a bare .NET cancellation message cannot be
          # attributed across the multi-GB assets this loop may fetch.
          throw "Downloading pinned runtime Release asset '$name' failed: $($_.Exception.Message)"
        }
        if (-not (Test-RuntimeReleaseFile -Path $temporary -Entry $entry)) {
          throw "Pinned runtime Release asset size/SHA256 mismatch: $name"
        }
        try {
          Move-RuntimeReleaseFile -Temporary $temporary -Destination $cached
        } catch {
          # Name the asset here too: the cache move can fail on its own
          # (scanner lock on the cached file, cache drift) and a bare
          # IOException cannot be attributed across the multi-GB assets this
          # loop may fetch.
          throw "Caching pinned runtime Release asset '$name' failed: $($_.Exception.Message)"
        }
      } finally {
        # A temp held by a scanner must not replace the in-flight failure with
        # a cleanup error (same policy as resolve-runtime's cleanup paths).
        try { [IO.File]::Delete((Get-ReleaseExtendedPath $temporary)) } catch { }
      }
    }
    $targetParent = Get-ReleasePlainParentPath $target
    [void][IO.Directory]::CreateDirectory((Get-ReleaseExtendedPath $targetParent))
    $temporary = Join-Path $targetParent ('.materialize-' + [Guid]::NewGuid().ToString('N'))
    try {
      try {
        [IO.File]::Copy((Get-ReleaseExtendedPath $cached), (Get-ReleaseExtendedPath $temporary), $false)
        if (-not (Test-RuntimeReleaseFile -Path $temporary -Entry $entry)) { throw 'Runtime cache changed while copying.' }
        Move-RuntimeReleaseFile -Temporary $temporary -Destination $target
      } catch {
        # Name the asset here too: the materialization copy can fail on its
        # own (scanner lock, cache drift) and a bare IOException cannot be
        # attributed across the multi-GB assets this loop may fetch.
        throw "Materializing pinned runtime Release asset '$name' failed: $($_.Exception.Message)"
      }
    } finally {
      try { [IO.File]::Delete((Get-ReleaseExtendedPath $temporary)) } catch { }
    }
  }
  Write-Host ("Verified Windows runtime Release assets: {0}; tag: {1}" -f $entries.Count, $tag)
}
