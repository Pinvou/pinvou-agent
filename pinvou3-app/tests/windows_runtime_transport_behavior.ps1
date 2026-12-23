$ErrorActionPreference = "Stop"

# Functional witness for the TLS-to-proxy transport on the shipped host: the
# node contract suites pin the source, and this suite runs the real tunnel
# (RuntimeReleaseTunnel.cs + release-assets.ps1 branch) against loopback
# TLS fixtures under the same Windows PowerShell that the shipped entry
# points spawn. The four-host allowlist in Assert-RuntimeReleaseUri stays
# closed, so the fixtures drive Connect-RuntimeReleaseTunnel/SendRequest --
# the production per-hop pieces -- directly; the redirect loop and the throw
# statements that consume them are pinned in the contract suite.

$appRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$transportPath = Join-Path $appRoot "src-tauri\packaging\windows\runtime\scripts\release-assets.ps1"
. $transportPath -ImportFunctionsOnly
# Load Body explicitly: release-assets.ps1 defines functions only and loads
# RuntimeReleaseBody.cs lazily inside Write-RuntimeReleaseDownload.
if (-not ('Pinvou.RuntimeRelease.Body' -as [type])) {
  Add-Type -Path (Join-Path (Split-Path -Parent $transportPath) 'RuntimeReleaseBody.cs')
}

function Assert-True {
  param([bool]$Condition, [string]$Message)
  if (-not $Condition) {
    throw $Message
  }
}

function Read-FixtureHead {
  param($Stream)
  $builder = New-Object System.Text.StringBuilder
  while ($true) {
    $value = $Stream.ReadByte()
    if ($value -lt 0) {
      throw "fixture stream ended before the head completed"
    }
    $null = $builder.Append([char]$value)
    $head = $builder.ToString()
    if ($head.EndsWith("`r`n`r`n", [System.StringComparison]::Ordinal)) {
      return $head
    }
    if ($builder.Length -ge 65536) {
      throw "fixture head exceeded the bound"
    }
  }
}

function Read-FixtureBytes {
  param($Stream, [int]$Count)
  $buffer = [byte[]]::new($Count)
  $offset = 0
  while ($offset -lt $Count) {
    $read = $Stream.Read($buffer, $offset, $Count - $offset)
    if ($read -le 0) {
      throw "fixture body ended at $offset of $Count"
    }
    $offset += $read
  }
  return $buffer
}

# Deterministic multi-record payload (TLS 1.2 records are ~16 KiB, so a 64 KiB
# body exercises several records across the tunnel).
$body = [byte[]]::new(65536)
for ($index = 0; $index -lt $body.Length; $index++) {
  $body[$index] = [byte]($index % 251)
}
$bodySha = [System.BitConverter]::ToString([System.Security.Cryptography.SHA256]::Create().ComputeHash($body))

$expectedAuthorization = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes('proxy-user:proxy-secret'))

# TLS fixtures through openssl: the shipped path must reject these
# certificates (default SslStream validation), so the fixture callbacks below
# are thumbprint-scoped trust, never a blanket accept.
$fixtureRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("pinvou-transport-contract-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $fixtureRoot -Force | Out-Null
if (-not (Get-Command openssl -ErrorAction SilentlyContinue)) {
  throw "the transport behavior fixture needs openssl on PATH (Git for Windows ships it)"
}

function Invoke-FixtureOpenSSL {
  # openssl writes its progress to STDERR, and under this suite's
  # $ErrorActionPreference = "Stop" a merged `2>&1` turns every progress
  # line into an ErrorRecord that THROWS on Windows PowerShell 5.1 (the
  # shipped host; PowerShell 7.4+ defaults
  # $PSNativeCommandUseErrorActionPreference to $false and hides this).
  # Drop the preference for the native call only; the exit code stays the
  # gate.
  param([string[]]$Arguments)
  $previousPreference = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try {
    $null = & openssl @Arguments 2>&1
  } finally {
    $ErrorActionPreference = $previousPreference
  }
  return $LASTEXITCODE
}

function New-FixtureCertificate {
  param([string]$Name, [string]$WorkDirectory)
  $keyPath = Join-Path $WorkDirectory "$Name.key"
  $certPath = Join-Path $WorkDirectory "$Name.crt"
  $pfxPath = Join-Path $WorkDirectory "$Name.pfx"
  $exitCode = Invoke-FixtureOpenSSL -Arguments @(
    'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
    '-keyout', $keyPath, '-out', $certPath, '-days', '2', '-subj', "//CN=$Name"
  )
  if ($exitCode -ne 0) {
    throw "openssl certificate generation failed for $Name (exit $exitCode)."
  }
  # PBE-SHA1-3DES keeps the PFX readable by .NET Framework's import on every
  # shipped host (OpenSSL 3 defaults to PBES2, which older Frameworks reject).
  $exitCode = Invoke-FixtureOpenSSL -Arguments @(
    'pkcs12', '-export', '-in', $certPath, '-inkey', $keyPath, '-out', $pfxPath,
    '-password', 'pass:pinvou-fixture', '-certpbe', 'PBE-SHA1-3DES', '-keypbe', 'PBE-SHA1-3DES'
  )
  if ($exitCode -ne 0) {
    throw "openssl pkcs12 export failed for $Name (exit $exitCode)."
  }
  return [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($pfxPath, 'pinvou-fixture')
}

$targetCertificate = New-FixtureCertificate -Name "pinvou-fixture-target" -WorkDirectory $fixtureRoot
$proxyCertificate = New-FixtureCertificate -Name "pinvou-fixture-proxy" -WorkDirectory $fixtureRoot
$targetThumbprint = $targetCertificate.Thumbprint
$proxyThumbprint = $proxyCertificate.Thumbprint

# Managed relay hand-off for the fixture proxy: the completion callback runs
# on a thread-pool thread where no PowerShell runspace exists, so it must be
# managed code (the same rule RuntimeReleaseBody.cs documents for its
# cancellation callback). Both tunnel endpoints are disposed only once the
# relay has drained in both directions.
if (-not ('Pinvou.Fixture.Relay' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Threading.Tasks;

namespace Pinvou.Fixture
{
    public static class Relay
    {
        public static void Start(Stream left, Stream right, IDisposable leftOwner, IDisposable rightOwner)
        {
            Task up = left.CopyToAsync(right);
            Task down = right.CopyToAsync(left);
            // Close both legs as soon as EITHER direction finishes: a target
            // that closes after its response must not wait on the reverse copy
            // (which only ends when the client closes, deadlocking EOF delivery).
            Task.Factory.ContinueWhenAny(new Task[] { up, down }, delegate
            {
                try { leftOwner.Dispose(); }
                catch { }
                try { rightOwner.Dispose(); }
                catch { }
            });
        }
    }
}
'@
}

# The fixture proxy answers CONNECT by relaying to the loopback fixture target
# regardless of the authority the client names, so the client can keep the
# production-shaped github.com target (the allowlist requires it) while every
# byte stays on loopback.
$targetState = [hashtable]::Synchronized(@{
  Requests = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
  Mode = "ok"
  Stop = $false
})
$proxyState = [hashtable]::Synchronized(@{
  Requests = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
  Stop = $false
})

$targetListener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$targetListener.Start()
$targetPort = $targetListener.LocalEndpoint.Port
$proxyListener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
$proxyListener.Start()
$proxyPort = $proxyListener.LocalEndpoint.Port
$v6Listener = $null
$v6Server = $null
$v6ProxyState = $null

$targetScript = @'
param($State, $Listener, $Certificate)
function Read-FixtureHead {
  param($Stream)
  $builder = New-Object System.Text.StringBuilder
  while ($true) {
    $value = $Stream.ReadByte()
    if ($value -lt 0) {
      throw "fixture stream ended before the head completed"
    }
    $null = $builder.Append([char]$value)
    $head = $builder.ToString()
    if ($head.EndsWith("`r`n`r`n", [System.StringComparison]::Ordinal)) {
      return $head
    }
    if ($builder.Length -ge 65536) {
      throw "fixture head exceeded the bound"
    }
  }
}
try {
  while (-not $State.Stop) {
    $client = $null
    try {
      try {
        $client = $Listener.AcceptTcpClient()
      } catch {
        if ($State.Stop) {
          break
        }
        # A torn accept (interrupted syscall) must not end the fixture loop.
        Start-Sleep -Milliseconds 50
        continue
      }
      $tls = [System.Net.Security.SslStream]::new($client.GetStream(), $false)
      try {
        $tls.AuthenticateAsServer($Certificate, $false, [System.Security.Authentication.SslProtocols]::Tls12, $false)
        $head = Read-FixtureHead -Stream $tls
        $null = $State.Requests.Add($head)
        $mode = [string]$State.Mode
        if ($mode -eq "silent") {
          # Accepts the request and stalls: poll Stop/mode so the runspace
          # exits promptly when EndInvoke is awaited during teardown.
          while (-not $State.Stop -and $State.Mode -eq "silent") {
            Start-Sleep -Milliseconds 50
          }
        } elseif ($mode -eq "redirect") {
          $head = "HTTP/1.1 302 Found`r`nLocation: /final.bin`r`nContent-Length: 0`r`nConnection: close`r`n`r`n"
          $bytes = [System.Text.Encoding]::ASCII.GetBytes($head)
          $tls.Write($bytes, 0, $bytes.Length)
        } elseif ($mode -eq "forbidden") {
          $head = "HTTP/1.1 403 Forbidden`r`nContent-Length: 0`r`nConnection: close`r`n`r`n"
          $bytes = [System.Text.Encoding]::ASCII.GetBytes($head)
          $tls.Write($bytes, 0, $bytes.Length)
        } elseif ($mode -eq "short") {
          # Announces the full length but closes after ten bytes: the exact-
          # byte lock must fail the transfer.
          $head = "HTTP/1.1 200 OK`r`nContent-Length: 65536`r`nConnection: close`r`n`r`n"
          $bytes = [System.Text.Encoding]::ASCII.GetBytes($head)
          $tls.Write($bytes, 0, $bytes.Length)
          $tls.Flush()
        } else {
          $head = "HTTP/1.1 200 OK`r`nContent-Length: 65536`r`nConnection: close`r`n`r`n"
          $bytes = [System.Text.Encoding]::ASCII.GetBytes($head)
          $tls.Write($bytes, 0, $bytes.Length)
          $tls.Flush()
          $body = [byte[]]::new(65536)
          for ($index = 0; $index -lt $body.Length; $index++) {
            $body[$index] = [byte]($index % 251)
          }
          $tls.Write($body, 0, $body.Length)
          $tls.Flush()
        }
      } finally {
        $tls.Dispose()
      }
    } catch {
      if ($State.Stop) {
        break
      }
      # A probe or torn handshake must not end the fixture loop.
      continue
    } finally {
      if ($null -ne $client) {
        $client.Dispose()
      }
    }
  }
} finally {
  $Listener.Stop()
}
'@

$proxyScript = @'
param($State, $Listener, $Certificate, $TargetPort, $ExpectedAuthorization)
function Read-FixtureHead {
  param($Stream)
  $builder = New-Object System.Text.StringBuilder
  while ($true) {
    $value = $Stream.ReadByte()
    if ($value -lt 0) {
      throw "fixture stream ended before the head completed"
    }
    $null = $builder.Append([char]$value)
    $head = $builder.ToString()
    if ($head.EndsWith("`r`n`r`n", [System.StringComparison]::Ordinal)) {
      return $head
    }
    if ($builder.Length -ge 65536) {
      throw "fixture head exceeded the bound"
    }
  }
}
try {
  while (-not $State.Stop) {
    $client = $null
    $target = $null
    $tls = $null
    $relayHandedOff = $false
    try {
      try {
        $client = $Listener.AcceptTcpClient()
      } catch {
        if ($State.Stop) {
          break
        }
        # A torn accept (interrupted syscall) must not end the fixture loop.
        Start-Sleep -Milliseconds 50
        continue
      }
      $tls = [System.Net.Security.SslStream]::new($client.GetStream(), $false)
      try {
        $tls.AuthenticateAsServer($Certificate, $false, [System.Security.Authentication.SslProtocols]::Tls12, $false)
        $head = Read-FixtureHead -Stream $tls
        $null = $State.Requests.Add($head)
        if ($ExpectedAuthorization -and (-not $head.Contains("Proxy-Authorization: Basic $ExpectedAuthorization"))) {
          $denied = [System.Text.Encoding]::ASCII.GetBytes("HTTP/1.1 407 Proxy Authentication Required`r`nProxy-Authenticate: Digest realm=`"secret-realm`", nonce=`"secret-nonce`"`r`nContent-Length: 0`r`n`r`n")
          $tls.Write($denied, 0, $denied.Length)
        } else {
          $granted = [System.Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 Connection established`r`n`r`n")
          $tls.Write($granted, 0, $granted.Length)
          $tls.Flush()
          $target = [System.Net.Sockets.TcpClient]::new("127.0.0.1", $TargetPort)
          # Relay through the proxy-side SslStream, not the raw socket: the
          # client's tunneled inner-TLS records arrive encrypted in the outer
          # client-proxy layer, and the raw stream would carry those outer
          # records to the target instead of the decrypted inner ones. The
          # relay is handed off and the loop keeps accepting: the shipped
          # transport opens a fresh tunnel per redirect hop, so a relay that
          # blocked this loop would strand the next CONNECT in the backlog
          # until the client aborted.
          $targetStream = $target.GetStream()
          [Pinvou.Fixture.Relay]::Start($tls, $targetStream, $tls, $target)
          $relayHandedOff = $true
        }
      } finally {
        if (-not $relayHandedOff) {
          $tls.Dispose()
        }
      }
    } catch {
      if ($State.Stop) {
        break
      }
      continue
    } finally {
      if (-not $relayHandedOff) {
        if ($null -ne $target) {
          $target.Dispose()
        }
        if ($null -ne $client) {
          $client.Dispose()
        }
      }
    }
  }
} finally {
  $Listener.Stop()
}
'@

function Start-FixtureServer {
  param([string]$Script, [hashtable]$State, $Listener, $Certificate, [int]$TargetPort = 0, [string]$ExpectedAuthorization = "")
  $runspace = [runspacefactory]::CreateRunspace()
  $runspace.Open()
  $powershell = [powershell]::Create()
  $powershell.Runspace = $runspace
  $null = $powershell.AddScript($Script)
  $null = $powershell.AddArgument($State).AddArgument($Listener).AddArgument($Certificate).AddArgument($TargetPort).AddArgument($ExpectedAuthorization)
  $handle = $powershell.BeginInvoke()
  return @{ Runspace = $runspace; PowerShell = $powershell; Handle = $handle }
}

$targetServer = Start-FixtureServer -Script $targetScript -State $targetState -Listener $targetListener -Certificate $targetCertificate
$proxyServer = Start-FixtureServer -Script $proxyScript -State $proxyState -Listener $proxyListener -Certificate $proxyCertificate -TargetPort $targetPort -ExpectedAuthorization $expectedAuthorization

$targetValidation = [System.Net.Security.RemoteCertificateValidationCallback] { param($sender, $certificate, $chain, $errors) $certificate.Thumbprint -ceq $targetThumbprint }
$proxyValidation = [System.Net.Security.RemoteCertificateValidationCallback] { param($sender, $certificate, $chain, $errors) $certificate.Thumbprint -ceq $proxyThumbprint }

try {
  Start-Sleep -Milliseconds 300
  # Proxy resolution keeps its contract for both branches: https addresses
  # resolve to an https WebProxy with scrubbed credentials on the address.
  $httpsProxy = Get-RuntimeReleaseProxy -Environment @{ HTTPS_PROXY = "https://proxy-user:proxy-secret@127.0.0.1:$proxyPort" }
  Assert-True ($null -ne $httpsProxy) "an https-scheme HTTPS_PROXY must resolve to a proxy object"
  Assert-True ([string]$httpsProxy.Address.Scheme -ceq 'https') "the resolved WebProxy address must keep the https scheme"
  Assert-True ($httpsProxy.Address.Host -ceq '127.0.0.1') "the resolved proxy endpoint must keep the proxy host"
  Assert-True (-not $httpsProxy.Address.UserInfo) "the proxy address must stay scrubbed of credentials"
  $credentials = $httpsProxy.Credentials -as [System.Net.NetworkCredential]
  Assert-True ($null -ne $credentials -and $credentials.UserName -ceq 'proxy-user' -and $credentials.Password -ceq 'proxy-secret') "the decoded proxy credentials must ride the credential object"

  $httpProxy = Get-RuntimeReleaseProxy -Environment @{ HTTPS_PROXY = "http://127.0.0.1:$proxyPort" }
  Assert-True ([string]$httpProxy.Address.Scheme -ceq 'http') "the http-scheme proxy keeps its HttpClient branch"
  Assert-True ($null -eq (Get-RuntimeReleaseProxy -Environment @{})) "no proxy environment must resolve to no proxy"

  # Bypass semantics mirror WebProxy for both branches and are evaluated
  # INDEPENDENTLY of HTTPS_PROXY: an operator who set
  # only NO_PROXY asked those hosts to connect directly.
  $bypassPatterns = Get-RuntimeReleaseBypassPatterns -Environment @{ NO_PROXY = "api.github.com,example.com" }
  Assert-True (Test-RuntimeReleaseProxyBypass -Patterns $bypassPatterns -Uri ([Uri]'https://api.github.com/pinvou-runtime/locked.bin')) "a listed NO_PROXY host must mark the target bypassed"
  Assert-True (Test-RuntimeReleaseProxyBypass -Patterns $bypassPatterns -Uri ([Uri]'https://example.com/locked.bin')) "the second NO_PROXY entry must bypass too"
  Assert-True (-not (Test-RuntimeReleaseProxyBypass -Patterns $bypassPatterns -Uri ([Uri]'https://github.com/locked.bin'))) "a host absent from NO_PROXY must stay proxied"
  $catchAll = Get-RuntimeReleaseBypassPatterns -Environment @{ NO_PROXY = "*" }
  Assert-True (Test-RuntimeReleaseProxyBypass -Patterns $catchAll -Uri ([Uri]'https://github.com/locked.bin')) "the '*' entry must bypass every target"
  Assert-True (-not (Test-RuntimeReleaseProxyBypass -Patterns @() -Uri ([Uri]'https://github.com/locked.bin'))) "an empty NO_PROXY must never claim bypass"
  # NO_PROXY without HTTPS_PROXY: the resolved proxy stays absent (the
  # HttpClient branch keeps the system default for unmatched hosts) while a
  # matching host still bypasses.
  $noOverrideProxy = Get-RuntimeReleaseProxy -Environment @{ NO_PROXY = "api.github.com,example.com" }
  Assert-True ($null -eq $noOverrideProxy) "NO_PROXY alone must not synthesize a proxy object"
  Assert-True (Test-RuntimeReleaseProxyBypass -Patterns $bypassPatterns -Uri ([Uri]'https://example.com/locked.bin')) "the NO_PROXY verdict holds with no proxy override configured"

  # Absent/empty/all-ignored NO_PROXY must yield a
  # NON-NULL empty bypass list -- the bare pipeline expression collapses an
  # empty output to $null and WebProxy.BypassList rejects null on the
  # shipped Framework host.
  foreach ($noProxyCase in @(@{ HTTPS_PROXY = "http://127.0.0.1:1" }, @{ HTTPS_PROXY = "http://127.0.0.1:1"; NO_PROXY = "" }, @{ HTTPS_PROXY = "http://127.0.0.1:1"; NO_PROXY = ",,," })) {
    $caseProxy = Get-RuntimeReleaseProxy -Environment $noProxyCase
    Assert-True ($null -ne $caseProxy) "a valid HTTPS_PROXY-only configuration must resolve a proxy object"
    Assert-True ($null -ne $caseProxy.BypassList) "the bypass list must stay a non-null collection when NO_PROXY is absent, empty, or all-ignored"
    Assert-True (@($caseProxy.BypassList).Count -eq 0) "the bypass list must be empty without usable NO_PROXY entries"
    Assert-True (-not (Test-RuntimeReleaseProxyBypass -Patterns $caseProxy.BypassList -Uri ([Uri]'https://github.com/locked.bin'))) "an empty bypass list must never claim bypass"
  }

  $requestTarget = [Uri]'https://github.com/pinvou-runtime/locked.bin'

  # Shipped-path fail-closed control: the production call passes no
  # validation callbacks, so the throwaway fixture certificates must be
  # rejected exactly like a hostile certificate would be.
  $rejected = $false
  try {
    $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(30))
    try {
      Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $deadline.Token | Out-Null
    } finally {
      $deadline.Dispose()
    }
  } catch {
    $rejected = $true
  }
  Assert-True $rejected "the shipped tunnel must keep default certificate validation (a self-signed fixture must be rejected)"
  Start-Sleep -Milliseconds 300

  # Wrong Basic credentials trigger a 407 carrying a non-Basic scheme and a
  # secret-looking realm: the error must name the scheme, keep the HTTP 407
  # prefix, and never echo the realm/nonce.
  $badProxy = Get-RuntimeReleaseProxy -Environment @{ HTTPS_PROXY = "https://proxy-user:wrong-secret@127.0.0.1:$proxyPort" }
  $badDeadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(30))
  try {
    $badTunnel = $null
    $msg407 = $null
    try {
      $badTunnel = Connect-RuntimeReleaseTunnel -Proxy $badProxy -Target $requestTarget -Cancellation $badDeadline.Token -ProxyCertificateValidation $proxyValidation
    } catch {
      $msg407 = [string]$_.Exception.GetBaseException().Message
    } finally {
      if ($null -ne $badTunnel) { $badTunnel.Dispose() }
    }
    Assert-True ($null -ne $msg407) "wrong Basic credentials must be rejected with HTTP 407"
    Assert-True $msg407.StartsWith("The Release proxy refused CONNECT with HTTP 407.", [System.StringComparison]::Ordinal) "407 message must keep its stable prefix (got: $msg407)"
    Assert-True $msg407.Contains("Digest") "407 message must list the advertised Proxy-Authenticate scheme token (got: $msg407)"
    Assert-True (-not $msg407.Contains("secret-realm") -and -not $msg407.Contains("secret-nonce")) "407 message must never echo realm or nonce values (got: $msg407)"
    Assert-True $msg407.Contains("Basic") "407 for a non-Basic-only challenge must mention Basic-only tunnel support (got: $msg407)"
  } finally {
    $badDeadline.Dispose()
  }
  Start-Sleep -Milliseconds 300

  # IPv6 loopback proxy connect: parameterless TcpClient() is IPv4-only on .NET
  # Framework, so an IPv6 proxy literal proves the per-family TcpClient path.
  $v6Listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::IPv6Loopback, 0)
  try {
    $v6Listener.Start()
    $v6Port = $v6Listener.LocalEndpoint.Port
    $v6ProxyState = [hashtable]::Synchronized(@{
      Requests = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
      Stop = $false
    })
    $v6Server = Start-FixtureServer -Script $proxyScript -State $v6ProxyState -Listener $v6Listener -Certificate $proxyCertificate -TargetPort $targetPort -ExpectedAuthorization $expectedAuthorization
    $v6Proxy = Get-RuntimeReleaseProxy -Environment @{ HTTPS_PROXY = "https://proxy-user:proxy-secret@[::1]:$v6Port" }
    $v6Deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(30))
    $v6Tunnel = $null
    try {
      $v6Tunnel = Connect-RuntimeReleaseTunnel -Proxy $v6Proxy -Target $requestTarget -Cancellation $v6Deadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
      $v6Status = $v6Tunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $v6Deadline.Token)
      Assert-True ($v6Status -eq 200) "IPv6 loopback proxy tunnel must connect and return HTTP 200 (got $v6Status)"
      Assert-True ($v6ProxyState.Requests.Count -eq 1) "IPv6 proxy must observe exactly one CONNECT request"
    } finally {
      if ($null -ne $v6Tunnel) { $v6Tunnel.Dispose() }
      $v6Deadline.Dispose()
    }
  } catch [System.Net.Sockets.SocketException] {
    if ($null -eq $v6Listener -or $v6Listener.LocalEndpoint -eq $null) {
      Write-Warning "IPv6 loopback unavailable on this host; skipping IPv6 proxy connect check"
      $v6Listener = $null
    } else {
      throw
    }
  }
  Start-Sleep -Milliseconds 300

  # End-to-end TLS-to-proxy: TLS with the proxy, CONNECT github.com:443 with
  # Basic credentials, TLS with the target through the tunnel, exact locked
  # body across it.
  $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(30))
  $tunnel = $null
  $proxyCountBeforeHappy = $proxyState.Requests.Count
  try {
    $tunnel = Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $deadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
    $status = $tunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $deadline.Token)
    Assert-True ($status -eq 200) "the tunneled GET must return 200 (got $status)"
    Assert-True ($tunnel.ContentLength -eq 65536) "the tunneled Content-Length must reach the caller"
    $receivedStream = [System.IO.MemoryStream]::new()
    try {
      [Pinvou.RuntimeRelease.Body]::Copy($tunnel.BodyStream, $receivedStream, [long]65536, $deadline.Token)
      $received = $receivedStream.ToArray()
    } finally {
      $receivedStream.Dispose()
    }
    Assert-True ($received.Length -eq 65536) "production Body.Copy must deliver the exact locked byte count"
    $receivedSha = [System.BitConverter]::ToString([System.Security.Cryptography.SHA256]::Create().ComputeHash($received))
    Assert-True ($receivedSha -ceq $bodySha) "the body must cross the TLS-to-proxy tunnel byte-exactly"

    $connectHead = [string]$proxyState.Requests[$proxyCountBeforeHappy]
    Assert-True ($connectHead.StartsWith('CONNECT github.com:443 HTTP/1.1', [System.StringComparison]::Ordinal)) "the proxy must observe the CONNECT authority form (got: $($connectHead.Split("`r")[0]))"
    Assert-True ($connectHead.Contains("Proxy-Authorization: Basic $expectedAuthorization")) "the CONNECT hop must carry the decoded proxy credentials as Basic"

    $getHead = [string]$targetState.Requests[$targetState.Requests.Count - 1]
    Assert-True ($getHead.StartsWith('GET /pinvou-runtime/locked.bin HTTP/1.1', [System.StringComparison]::Ordinal)) "the target must observe the origin-form GET (got: $($getHead.Split("`r")[0]))"
    Assert-True ($getHead.Contains('Host: github.com')) "the tunneled GET must carry the target Host header"
    Assert-True ($getHead.Contains('User-Agent: pinvou-windows-runtime/1')) "the tunneled GET must identify the pinned transport"
    Assert-True ($getHead.Contains('Connection: close')) "the tunneled GET must close after the locked body"

    # Redirect and status plumbing through the tunnel response head.
    Start-Sleep -Milliseconds 300
    $targetState.Mode = "redirect"
    $redirectTunnel = Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $deadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
    try {
      $redirectStatus = $redirectTunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $deadline.Token)
      Assert-True ($redirectStatus -eq 302) "the redirect hop must surface its status through the tunnel (got $redirectStatus)"
      Assert-True ([string]$redirectTunnel.Headers['Location'] -ceq '/final.bin') "the Location header must reach the redirect loop through the tunnel headers"
    } finally {
      $redirectTunnel.Dispose()
    }

    Start-Sleep -Milliseconds 300
    $targetState.Mode = "forbidden"
    $forbiddenTunnel = Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $deadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
    try {
      $forbiddenStatus = $forbiddenTunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $deadline.Token)
      Assert-True ($forbiddenStatus -eq 403) "a non-200 status must surface so the hop throws (got $forbiddenStatus)"
    } finally {
      $forbiddenTunnel.Dispose()
    }

    # Truncated body: the exact-byte lock must fail the transfer over the
    # tunnel stream exactly like it does over HttpClient.
    Start-Sleep -Milliseconds 300
    $targetState.Mode = "short"
    $shortTunnel = Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $deadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
    try {
      $null = $shortTunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $deadline.Token)
      $output = Join-Path $fixtureRoot "short-body.bin"
      $outputStream = $null
      $truncated = $false
      $truncatedMessage = ""
      try {
        $outputStream = [System.IO.File]::Open($output, [System.IO.FileMode]::CreateNew)
        [Pinvou.RuntimeRelease.Body]::Copy($shortTunnel.BodyStream, $outputStream, [long]65536, $deadline.Token) | Out-Null
      } catch {
        $truncated = $true
        $truncatedMessage = [string]$_.Exception.Message
      } finally {
        if ($null -ne $outputStream) {
          $outputStream.Dispose()
        }
      }
      Assert-True $truncated "a truncated tunnel body must fail the exact-byte lock"
      Assert-True ($truncatedMessage -notmatch 'Unable to find type|Could not find type') "the exact-byte lock must run against a loaded Body type (got: $truncatedMessage)"
    } finally {
      $shortTunnel.Dispose()
    }

    # Header-phase cancellation: a target that accepts the request but never
    # answers must be cut off by the per-hop deadline, not parked forever on
    # a synchronous read (Connect's registration has
    # ended and Body.Copy's has not started, so SendRequest owns this gap).
    $targetState.Mode = "silent"
    Start-Sleep -Milliseconds 300
    $silentDeadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromMilliseconds(500))
    $silentTunnel = Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $silentDeadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
    try {
      $sendStarted = [System.Diagnostics.Stopwatch]::StartNew()
      $cancelledPromptly = $false
      try {
        $null = $silentTunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $silentDeadline.Token)
      } catch {
        $elapsedMs = $sendStarted.ElapsedMilliseconds
        if ($elapsedMs -lt 5000 -and $_.Exception.ToString() -match 'OperationCanceledException|TaskCanceledException') {
          $cancelledPromptly = $true
        }
      }
      Assert-True $cancelledPromptly "a silent target must be cut off by the deadline promptly (took $($sendStarted.ElapsedMilliseconds) ms)"
    } finally {
      $silentTunnel.Dispose()
      $silentDeadline.Dispose()
    }
    $targetState.Mode = "ok"
  } finally {
    if ($null -ne $tunnel) {
      $tunnel.Dispose()
    }
    $deadline.Dispose()
  }

  Write-Host "Windows runtime transport behavior: ok"
} finally {
  $targetState.Stop = $true
  $proxyState.Stop = $true
  if ($null -ne $v6ProxyState) { $v6ProxyState.Stop = $true }
  $targetListener.Stop()
  $proxyListener.Stop()
  if ($null -ne $v6Listener) { try { $v6Listener.Stop() } catch { } }
  $servers = @($targetServer, $proxyServer)
  if ($null -ne $v6Server) { $servers += $v6Server }
  foreach ($server in $servers) {
    try {
      $null = $server.PowerShell.EndInvoke($server.Handle)
    } catch {
      # A listener torn down mid-accept exits with an exception; the Stop
      # flag is the source of truth for the fixture lifecycle.
    }
    $server.PowerShell.Dispose()
    $server.Runspace.Dispose()
  }
  Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
}
