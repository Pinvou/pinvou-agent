$ErrorActionPreference = "Stop"

# Functional witness for the TLS-to-proxy transport on the shipped host: the
# node contract suites pin the source, and this suite runs the real tunnel
# (RuntimeReleaseTunnel.cs + release-assets.ps1 branch) against loopback
# TLS fixtures under the same Windows PowerShell that the shipped entry
# points spawn. Per-hop framing, cert validation and cancellation run through
# Connect-RuntimeReleaseTunnel/SendRequest directly, and Write-RuntimeReleaseDownload
# itself is pinned via AST and driven behaviorally in an isolated child scope
# (its https-proxy tunnel predicate forced on for pwsh 7 hosts too) so the
# production tunnel call's cert/cancellation glue cannot silently regress.

$appRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$transportPath = Join-Path $appRoot "src-tauri\packaging\windows\runtime\scripts\release-assets.ps1"
. $transportPath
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

# An already-expired leaf (CN=github.com, matching the request target name) signed
# by a throwaway local CA via openssl ca -startdate/-enddate, which both OpenSSL
# and LibreSSL support. Used to witness expiry policy errors in target validation.
function New-FixtureExpiredCertificate {
  param([string]$WorkDirectory)
  $caDirectory = Join-Path $WorkDirectory 'expired-ca'
  New-Item -ItemType Directory -Path $caDirectory -Force | Out-Null
  $caKey = Join-Path $caDirectory 'ca.key'
  $caCert = Join-Path $caDirectory 'ca.crt'
  $leafKey = Join-Path $caDirectory 'leaf.key'
  $leafCsr = Join-Path $caDirectory 'leaf.csr'
  $leafCert = Join-Path $caDirectory 'leaf.crt'
  $leafPfx = Join-Path $caDirectory 'leaf.pfx'
  $configPath = Join-Path $caDirectory 'ca.cnf'
  $exitCode = Invoke-FixtureOpenSSL -Arguments @(
    'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
    '-keyout', $caKey, '-out', $caCert, '-days', '2', '-subj', '/CN=pinvou-expired-ca'
  )
  if ($exitCode -ne 0) { throw "openssl expired-CA generation failed (exit $exitCode)." }
  $exitCode = Invoke-FixtureOpenSSL -Arguments @(
    'req', '-newkey', 'rsa:2048', '-nodes',
    '-keyout', $leafKey, '-out', $leafCsr, '-subj', '/CN=github.com'
  )
  if ($exitCode -ne 0) { throw "openssl expired-leaf CSR generation failed (exit $exitCode)." }
  # Absolute forward-slash paths keep openssl ca's database/serial/.old/serial
  # outputs inside $caDirectory regardless of the caller's working directory.
  $caDirForward = $caDirectory.Replace('\', '/')
  @(
    '[ ca ]'
    'default_ca = CA_default'
    '[ CA_default ]'
    "database = ""$caDirForward/index.txt"""
    "serial = ""$caDirForward/serial.txt"""
    'default_md = sha256'
    'policy = policy_any'
    "new_certs_dir = ""$caDirForward"""
    '[ policy_any ]'
    'commonName = supplied'
  ) | Set-Content -LiteralPath $configPath -Encoding ASCII
  [IO.File]::WriteAllText((Join-Path $caDirectory 'index.txt'), '')
  [IO.File]::WriteAllText((Join-Path $caDirectory 'serial.txt'), '01')
  $exitCode = Invoke-FixtureOpenSSL -Arguments @(
    'ca', '-batch', '-config', $configPath, '-keyfile', $caKey, '-cert', $caCert,
    '-in', $leafCsr, '-out', $leafCert,
    '-startdate', '20200101000000Z', '-enddate', '20200102000000Z'
  )
  if ($exitCode -ne 0) { throw "openssl expired-leaf signing failed (exit $exitCode)." }
  $exitCode = Invoke-FixtureOpenSSL -Arguments @(
    'pkcs12', '-export', '-in', $leafCert, '-inkey', $leafKey, '-out', $leafPfx,
    '-password', 'pass:pinvou-fixture', '-certpbe', 'PBE-SHA1-3DES', '-keypbe', 'PBE-SHA1-3DES',
    '-certfile', $caCert
  )
  if ($exitCode -ne 0) { throw "openssl expired-leaf pkcs12 export failed (exit $exitCode)." }
  return [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($leafPfx, 'pinvou-fixture')
}

$targetCertificate = New-FixtureCertificate -Name "pinvou-fixture-target" -WorkDirectory $fixtureRoot
$proxyCertificate = New-FixtureCertificate -Name "pinvou-fixture-proxy" -WorkDirectory $fixtureRoot
$expiredCertificate = New-FixtureExpiredCertificate -WorkDirectory $fixtureRoot
$wrongHostCertificate = New-FixtureCertificate -Name "wrong-host.invalid" -WorkDirectory $fixtureRoot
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
  Clients = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
  Mode = "ok"
  RawHead = ""
  RawBody = $null
  AlternateCertificate = $null
  Stop = $false
})
$proxyState = [hashtable]::Synchronized(@{
  Requests = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
  Clients = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
  Upstreams = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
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
  $headDeadline = [DateTime]::UtcNow.AddSeconds(20)
  while ($true) {
    if ($State.Stop -or [DateTime]::UtcNow -gt $headDeadline) {
      throw "fixture head read aborted by stop flag or 20s deadline"
    }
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
function Invoke-FixtureServerTlsHandshake {
  param($Tls, $Certificate)
  $pending = $Tls.BeginAuthenticateAsServer($Certificate, $false, [System.Security.Authentication.SslProtocols]::Tls12, $false, $null, $null)
  try {
    if (-not $pending.AsyncWaitHandle.WaitOne([TimeSpan]::FromSeconds(15))) {
      throw "fixture server TLS handshake exceeded its 15-second bound"
    }
    $Tls.EndAuthenticateAsServer($pending)
  } finally {
    $pending.AsyncWaitHandle.Dispose()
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
      $client.ReceiveTimeout = 15000
      $client.SendTimeout = 15000
      $null = $State.Clients.Add($client)
      $tls = [System.Net.Security.SslStream]::new($client.GetStream(), $false)
      try {
        $activeCertificate = $Certificate
        if ($null -ne $State.AlternateCertificate) {
          $activeCertificate = $State.AlternateCertificate
        }
        Invoke-FixtureServerTlsHandshake -Tls $tls -Certificate $activeCertificate
        $head = Read-FixtureHead -Stream $tls
        $null = $State.Requests.Add($head)
        $mode = [string]$State.Mode
        if ($mode -eq "raw") {
          $rawBytes = [System.Text.Encoding]::ASCII.GetBytes([string]$State.RawHead)
          $tls.Write($rawBytes, 0, $rawBytes.Length)
          if ($null -ne $State.RawBody) {
            $rawBody = [byte[]]$State.RawBody
            if ($rawBody.Length -gt 0) {
              $tls.Write($rawBody, 0, $rawBody.Length)
            }
          }
          $tls.Flush()
        } elseif ($mode -eq "silent") {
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
  $headDeadline = [DateTime]::UtcNow.AddSeconds(20)
  while ($true) {
    if ($State.Stop -or [DateTime]::UtcNow -gt $headDeadline) {
      throw "fixture head read aborted by stop flag or 20s deadline"
    }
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
function Invoke-FixtureServerTlsHandshake {
  param($Tls, $Certificate)
  $pending = $Tls.BeginAuthenticateAsServer($Certificate, $false, [System.Security.Authentication.SslProtocols]::Tls12, $false, $null, $null)
  try {
    if (-not $pending.AsyncWaitHandle.WaitOne([TimeSpan]::FromSeconds(15))) {
      throw "fixture server TLS handshake exceeded its 15-second bound"
    }
    $Tls.EndAuthenticateAsServer($pending)
  } finally {
    $pending.AsyncWaitHandle.Dispose()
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
      $client.ReceiveTimeout = 15000
      $client.SendTimeout = 15000
      $null = $State.Clients.Add($client)
      $tls = [System.Net.Security.SslStream]::new($client.GetStream(), $false)
      try {
        Invoke-FixtureServerTlsHandshake -Tls $tls -Certificate $Certificate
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
          $null = $State.Upstreams.Add($target)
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

  # Bounded negative-connect helper: any unexpectedly returned tunnel is
  # disposed in finally BEFORE assertions run, so a cert-validation regression
  # neither leaks an open tunnel nor hangs the fixture server/teardown. Every
  # attempt carries a CTS deadline and must fail well inside it.
  function Assert-TunnelConnectRejected {
    param(
      $Proxy, [Uri]$Target, $ProxyCertificateValidation, $TargetCertificateValidation,
      [string]$Label, [int]$TimeoutSeconds = 20
    )
    $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($TimeoutSeconds))
    $returnedTunnel = $null
    $caught = $null
    $timer = [System.Diagnostics.Stopwatch]::StartNew()
    try {
      try {
        $connectArgs = @{
          Proxy = $Proxy
          Target = $Target
          Cancellation = $deadline.Token
        }
        if ($null -ne $ProxyCertificateValidation) { $connectArgs.ProxyCertificateValidation = $ProxyCertificateValidation }
        if ($null -ne $TargetCertificateValidation) { $connectArgs.TargetCertificateValidation = $TargetCertificateValidation }
        $returnedTunnel = Connect-RuntimeReleaseTunnel @connectArgs
      } catch {
        $caught = $_
      }
    } finally {
      if ($null -ne $returnedTunnel) {
        try { $returnedTunnel.Dispose() } catch { }
      }
      $deadline.Dispose()
      $timer.Stop()
    }
    Assert-True ($null -ne $caught) "$Label failed: the tunnel unexpectedly connected in $($timer.ElapsedMilliseconds) ms (unexpected tunnel disposed)"
    Assert-True ($timer.ElapsedMilliseconds -lt ($TimeoutSeconds * 1000)) "$Label failed: rejection took $($timer.ElapsedMilliseconds) ms (bound $TimeoutSeconds s)"
    return [string]$caught.Exception.ToString()
  }

  # Shipped-path fail-closed control: the production call passes no
  # validation callbacks, so the throwaway fixture certificates must be
  # rejected exactly like a hostile certificate would be.
  $null = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $null -TargetCertificateValidation $null -Label "shipped default certificate validation"

  # Target-only default validation: trust the fixture proxy cert so CONNECT
  # succeeds, then verify the self-signed TARGET cert is still rejected by
  # default SslStream validation when no target callback is passed.
  $proxyRequestsBeforeDefaultTarget = $proxyState.Requests.Count
  $defaultTargetError = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $null -Label "default target certificate validation"
  Assert-True ($proxyState.Requests.Count -gt $proxyRequestsBeforeDefaultTarget) "default target cert check must pass the proxy CONNECT hop and fail at the target handshake (non-vacuous target validation witness; before=$proxyRequestsBeforeDefaultTarget after=$($proxyState.Requests.Count); error=$defaultTargetError)"

  # Explicit strict target pinning callback: mismatch against a different
  # thumbprint must be rejected and the callback must actually be consulted.
  $wrongPinCallback = [System.Net.Security.RemoteCertificateValidationCallback] { param($sender, $certificate, $chain, $errors) $certificate.Thumbprint -ceq $proxyThumbprint }
  $null = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $wrongPinCallback -Label "mismatched target thumbprint pin"

  # Strict policy callback on a hostname-mismatched certificate: the tunnel
  # must pass real SslPolicyErrors to -TargetCertificateValidation and honor
  # its rejection (RemoteCertificateNameMismatch for CN=wrong-host.invalid
  # presented to SNI/target github.com).
  $nameProbe = @{ Errors = $null; Thumbprint = $null }
  $strictPolicyCallback = [System.Net.Security.RemoteCertificateValidationCallback] {
    param($sender, $certificate, $chain, $errors)
    $nameProbe.Errors = $errors
    $nameProbe.Thumbprint = $certificate.Thumbprint
    return ($errors -eq [System.Net.Security.SslPolicyErrors]::None)
  }
  $targetState.AlternateCertificate = $wrongHostCertificate
  try {
    $null = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $strictPolicyCallback -Label "target hostname mismatch under strict policy callback"
  } finally {
    $targetState.AlternateCertificate = $null
  }
  Assert-True ($nameProbe.Thumbprint -ceq $wrongHostCertificate.Thumbprint) "target policy callback must receive the wrong-host target certificate"
  Assert-True (([int]$nameProbe.Errors -band [int][System.Net.Security.SslPolicyErrors]::RemoteCertificateNameMismatch) -ne 0) "target policy callback must receive RemoteCertificateNameMismatch (got: $($nameProbe.Errors))"

  # Expiry enforcement: an expired cert (CN=github.com, NotAfter in 2020) is
  # rejected both by default SslStream validation and by a strict policy
  # callback, which observes RemoteCertificateChainErrors from SslStream.
  $targetState.AlternateCertificate = $expiredCertificate
  try {
    $null = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $null -Label "expired target certificate under default validation"
    $nameProbe.Errors = $null
    $nameProbe.Thumbprint = $null
    $null = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $strictPolicyCallback -Label "expired target certificate under strict policy callback"
  } finally {
    $targetState.AlternateCertificate = $null
  }
  Assert-True ($nameProbe.Thumbprint -ceq $expiredCertificate.Thumbprint) "expiry policy callback must receive the expired target certificate"
  Assert-True (([int]$nameProbe.Errors -band [int][System.Net.Security.SslPolicyErrors]::RemoteCertificateChainErrors) -ne 0) "expired target certificate must surface chain errors to the callback (got: $($nameProbe.Errors))"
  Assert-True ($expiredCertificate.NotAfter -lt [DateTime]::Now) "expiry fixture certificate must actually be expired on this host"

  # Revocation policy witness through -TargetCertificateValidation: a pinning
  # callback enforcing a revoked-thumbprint denylist must have its rejection
  # honored by the tunnel handshake (checkCertificateRevocation on system
  # stores stays false in production, so policy revocation belongs to the
  # caller's callback; verify the tunnel enforces that callback decision).
  $revocationProbe = @{ Calls = 0 }
  $revocationCallback = [System.Net.Security.RemoteCertificateValidationCallback] {
    param($sender, $certificate, $chain, $errors)
    $revocationProbe.Calls++
    $revokedThumbprints = @($targetThumbprint)
    return ($certificate.Thumbprint -ceq $targetThumbprint -and $certificate.Thumbprint -notin $revokedThumbprints)
  }
  $null = Assert-TunnelConnectRejected -Proxy $httpsProxy -Target $requestTarget -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $revocationCallback -Label "revoked-thumbprint target pinning policy"
  Assert-True ($revocationProbe.Calls -ge 1) "revocation policy callback must be invoked during target TLS validation"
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
  $v6Bound = $false
  try {
    $v6Listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::IPv6Loopback, 0)
    $v6Listener.Start()
    $v6Bound = $true
    $v6Port = $v6Listener.LocalEndpoint.Port
    $v6ProxyState = [hashtable]::Synchronized(@{
      Requests = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
      Clients = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
      Upstreams = [System.Collections.ArrayList]::Synchronized((New-Object System.Collections.ArrayList))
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
    # TcpListener.LocalEndpoint is non-null even after a failed bind, so gate
    # the skip on whether Start() actually bound. Failures AFTER a successful
    # bind are transport regressions and must fail the suite.
    if (-not $v6Bound) {
      Write-Warning "IPv6 loopback unavailable on this host ($($_.Exception.SocketErrorCode)); skipping IPv6 proxy connect check"
      if ($null -ne $v6Listener) { try { $v6Listener.Stop() } catch { } }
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

  # Response framing witnesses through the real tunnel SendRequest parser.
  # Each fixture response closes its connection after the raw head/body, and
  # every attempt is bounded by a 20s CTS plus tunnel disposal in finally.
  function Invoke-RawTunnelResponse {
    param([string]$RawHead, [byte[]]$RawBody = $null)
    $targetState.Mode = "raw"
    $targetState.RawHead = $RawHead
    $targetState.RawBody = $RawBody
    $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(20))
    $rawTunnel = $null
    try {
      $rawTunnel = Connect-RuntimeReleaseTunnel -Proxy $httpsProxy -Target $requestTarget -Cancellation $deadline.Token -ProxyCertificateValidation $proxyValidation -TargetCertificateValidation $targetValidation
      try {
        $status = $rawTunnel.SendRequest($requestTarget, 'pinvou-windows-runtime/1', $deadline.Token)
        $headersCopy = @{}
        foreach ($key in $rawTunnel.Headers.Keys) { $headersCopy[$key] = $rawTunnel.Headers[$key] }
        return @{ Threw = $false; Status = $status; Headers = $headersCopy; ContentLength = $rawTunnel.ContentLength; Error = $null }
      } finally {
        $rawTunnel.Dispose()
      }
    } catch {
      return @{ Threw = $true; Status = $null; Headers = $null; ContentLength = $null; Error = [string]$_.Exception.ToString() }
    } finally {
      $targetState.Mode = "ok"
      $targetState.RawHead = ""
      $targetState.RawBody = $null
      $deadline.Dispose()
    }
  }

  $chunkedBody = [byte[]]@(52, 13, 10, 87, 105, 107, 105, 13, 10, 48, 13, 10, 13, 10)
  $teChunked = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: chunked`r`nConnection: close`r`n`r`n" -RawBody $chunkedBody
  Assert-True ($teChunked.Threw -and $teChunked.Error.Contains('Transfer-Encoding')) "a 200 chunked body must be rejected before body copy (got: $($teChunked.Status) / $($teChunked.Error))"

  $teDupA = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: chunked`r`nTransfer-Encoding: identity`r`nConnection: close`r`n`r`n"
  Assert-True ($teDupA.Threw -and $teDupA.Error.Contains('Transfer-Encoding')) "duplicate TE headers (chunked then identity) must be rejected, never overwritten to identity (got: $($teDupA.Status))"
  $teDupB = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: identity`r`nTransfer-Encoding: chunked`r`nConnection: close`r`n`r`n"
  Assert-True ($teDupB.Threw -and $teDupB.Error.Contains('Transfer-Encoding')) "duplicate TE headers (identity then chunked) must be rejected"
  $teDupSame = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: identity`r`nTransfer-Encoding: identity`r`nConnection: close`r`n`r`n"
  Assert-True ($teDupSame.Threw) "duplicate identity TE header lines must also be refused closed"
  $teList = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: chunked, identity`r`nConnection: close`r`n`r`n"
  Assert-True ($teList.Threw -and $teList.Error.Contains('Transfer-Encoding')) "comma-listed TE codings must be rejected"
  $teIdentityList = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: identity, identity`r`nConnection: close`r`n`r`n"
  Assert-True ($teIdentityList.Threw -and $teIdentityList.Error.Contains('Transfer-Encoding')) "multi-value identity TE list must be rejected"

  $teIdentityOnly = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: identity`r`nConnection: close`r`n`r`n"
  Assert-True (-not $teIdentityOnly.Threw -and $teIdentityOnly.Status -eq 200) "single identity TE without Content-Length remains allowed per the tunnel's framing posture (got: $($teIdentityOnly.Error))"
  $teClAmbiguous = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: identity`r`nContent-Length: 65536`r`nConnection: close`r`n`r`n"
  Assert-True ($teClAmbiguous.Threw) "TE combined with Content-Length on a 200 must be refused as ambiguous framing"
  $teChunkedCl = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nTransfer-Encoding: chunked`r`nContent-Length: 4`r`nConnection: close`r`n`r`n"
  Assert-True ($teChunkedCl.Threw -and $teChunkedCl.Error.Contains('Transfer-Encoding')) "chunked TE + CL on a 200 must be rejected"

  # Non-200 statuses are never body-copied by Write-RuntimeReleaseDownload:
  # chunked redirects must surface 302 + Location for the redirect loop, and
  # chunked CDN error pages must surface the real HTTP status.
  $teRedirect = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 302 Found`r`nLocation: /final.bin`r`nTransfer-Encoding: chunked`r`nContent-Length: 0`r`nConnection: close`r`n`r`n" -RawBody $chunkedBody
  Assert-True (-not $teRedirect.Threw -and $teRedirect.Status -eq 302) "302 + chunked must return 302 status rather than failing on TE framing (got: $($teRedirect.Error))"
  Assert-True ([string]$teRedirect.Headers['Location'] -ceq '/final.bin') "302 + chunked must preserve the Location header for redirect following"
  $teForbiddenChunked = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 403 Forbidden`r`nTransfer-Encoding: chunked`r`nConnection: close`r`n`r`n" -RawBody $chunkedBody
  Assert-True (-not $teForbiddenChunked.Threw -and $teForbiddenChunked.Status -eq 403) "403 + chunked must surface HTTP 403 rather than masking it with a TE exception (got: $($teForbiddenChunked.Error))"
  $teUnavailableChunked = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 503 Service Unavailable`r`nTransfer-Encoding: chunked`r`nConnection: close`r`n`r`n" -RawBody $chunkedBody
  Assert-True (-not $teUnavailableChunked.Threw -and $teUnavailableChunked.Status -eq 503) "503 + chunked must surface HTTP 503 (got: $($teUnavailableChunked.Error))"

  $clGarbage = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nContent-Length: not-a-number`r`nConnection: close`r`n`r`n"
  Assert-True ($clGarbage.Threw -and $clGarbage.Error.Contains('Content-Length')) "unparseable Content-Length must fail closed instead of becoming null (got: $($clGarbage.Status))"
  $clNegative = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nContent-Length: -5`r`nConnection: close`r`n`r`n"
  Assert-True ($clNegative.Threw -and $clNegative.Error.Contains('Content-Length')) "negative Content-Length must be rejected"
  $clSigned = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nContent-Length: +65536`r`nConnection: close`r`n`r`n"
  Assert-True ($clSigned.Threw -and $clSigned.Error.Contains('Content-Length')) "signed Content-Length must be rejected (only digits allowed)"
  $clConflict = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nContent-Length: 65536`r`nContent-Length: 10`r`nConnection: close`r`n`r`n"
  Assert-True ($clConflict.Threw) "conflicting duplicate Content-Length must be rejected"
  $clIdentical = Invoke-RawTunnelResponse -RawHead "HTTP/1.1 200 OK`r`nContent-Length: 65536`r`nContent-Length: 65536`r`nConnection: close`r`n`r`n"
  Assert-True (-not $clIdentical.Threw -and $clIdentical.Status -eq 200 -and $clIdentical.ContentLength -eq 65536) "identical duplicate Content-Length headers remain accepted"

  # S1 / S2 production witness: pin Write-RuntimeReleaseDownload's AST call
  # statement (exact arguments, no cert-callback parameter, bounded deadline)
  # AND drive the real Write-RuntimeReleaseDownload loop/tunnel branch in a
  # child scope. AST parser APIs work identically on Windows PowerShell 5.1.
  $parseTokens = $null
  $parseErrors = $null
  $transportAst = [System.Management.Automation.Language.Parser]::ParseFile($transportPath, [ref]$parseTokens, [ref]$parseErrors)
  Assert-True ($parseErrors.Count -eq 0) "release-assets.ps1 must parse cleanly for AST witness checks"
  $functionAsts = $transportAst.FindAll({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true)
  $downloadFnAst = @($functionAsts | Where-Object { $_.Name -eq 'Write-RuntimeReleaseDownload' })[0]
  $connectFnAst = @($functionAsts | Where-Object { $_.Name -eq 'Connect-RuntimeReleaseTunnel' })[0]
  Assert-True ($null -ne $downloadFnAst -and $null -ne $connectFnAst) "AST witness must locate Write-RuntimeReleaseDownload and Connect-RuntimeReleaseTunnel"

  $downloadCalls = @($downloadFnAst.FindAll({
    param($node) $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq 'Connect-RuntimeReleaseTunnel'
  }, $true))
  Assert-True ($downloadCalls.Count -eq 1) "Write-RuntimeReleaseDownload must invoke Connect-RuntimeReleaseTunnel exactly once (found $($downloadCalls.Count))"
  $callElements = $downloadCalls[0].CommandElements
  $callParams = @{}
  $cursor = 1
  while ($cursor -lt $callElements.Count) {
    $element = $callElements[$cursor]
    Assert-True ($element -is [System.Management.Automation.Language.CommandParameterAst]) "production tunnel call must only use named parameters (no positional or splatted arguments); unexpected element: $($element.Extent.Text)"
    Assert-True (($cursor + 1) -lt $callElements.Count) "tunnel call parameter $($element.ParameterName) must have an argument"
    $argAst = $callElements[$cursor + 1]
    Assert-True ($argAst -isnot [System.Management.Automation.Language.CommandParameterAst]) "tunnel call parameter $($element.ParameterName) must not swallow the next parameter as its argument"
    $callParams[$element.ParameterName] = ($argAst.Extent.Text -replace '\s+', '')
    $cursor += 2
  }
  Assert-True (($callParams.Keys | Sort-Object) -join ',' -ceq 'Cancellation,Proxy,Target') "production tunnel call must pass only Proxy, Target, Cancellation (no accept-all cert callback parameter); got: $(($callParams.Keys | Sort-Object) -join ',')"
  Assert-True ($callParams['Proxy'] -ceq '$proxy' -and $callParams['Target'] -ceq '$Uri') "production tunnel call must pass -Proxy `$proxy -Target `$Uri"
  Assert-True ($callParams['Cancellation'] -ceq '$deadline.Token') "production tunnel call must pass -Cancellation `$deadline.Token (got: $($callParams['Cancellation']))"
  $assignmentParent = $downloadCalls[0].Parent
  while ($null -ne $assignmentParent -and $assignmentParent -isnot [System.Management.Automation.Language.AssignmentStatementAst]) { $assignmentParent = $assignmentParent.Parent }
  Assert-True ($null -ne $assignmentParent -and $assignmentParent.Left.Extent.Text.Trim() -ceq '$tunnel') "production tunnel call must assign its result to `$tunnel"
  $downloadTextCompact = $downloadFnAst.Extent.Text -replace '\s+', ''
  Assert-True ($downloadTextCompact -notmatch 'CancellationToken\]::None') "Write-RuntimeReleaseDownload must never pass CancellationToken.None"
  $deadlineAssignments = @($downloadFnAst.FindAll({
    param($node) $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and $node.Left.Extent.Text.Trim() -ceq '$deadline'
  }, $true))
  Assert-True ($deadlineAssignments.Count -eq 1 -and $deadlineAssignments[0].Right.Extent.Text -match 'CancellationTokenSource' -and $deadlineAssignments[0].Right.Extent.Text -match 'TimeSpan' -and $deadlineAssignments[0].Right.Extent.Text -notmatch 'Infinite') "per-hop `$deadline must be created from a bounded TimeSpan CancellationTokenSource"

  $connectParams = $connectFnAst.Body.ParamBlock.Parameters
  foreach ($callbackParamName in @('ProxyCertificateValidation', 'TargetCertificateValidation')) {
    $paramAst = @($connectParams | Where-Object { $_.Name.VariablePath.UserPath -ceq $callbackParamName })[0]
    Assert-True ($null -ne $paramAst -and $null -ne $paramAst.DefaultValue -and $paramAst.DefaultValue.Extent.Text.Trim() -ceq '$null') "Connect-RuntimeReleaseTunnel default -$callbackParamName must remain `$null (default SslStream validation)"
  }
  $tunnelConnectCalls = @($connectFnAst.FindAll({
    param($node) $node -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and $node.Member.Extent.Text -eq 'Connect' -and $node.Expression.Extent.Text.Contains('Tunnel')
  }, $true))
  Assert-True ($tunnelConnectCalls.Count -eq 1) "Connect-RuntimeReleaseTunnel must call Tunnel.Connect once"
  $tunnelArgs = $tunnelConnectCalls[0].Arguments
  Assert-True ($tunnelArgs.Count -eq 9 -and ($tunnelArgs[6].Extent.Text -replace '\s+', '') -ceq '$Cancellation' -and ($tunnelArgs[7].Extent.Text -replace '\s+', '') -ceq '$ProxyCertificateValidation' -and ($tunnelArgs[8].Extent.Text -replace '\s+', '') -ceq '$TargetCertificateValidation') "Tunnel.Connect must receive the forwarded Cancellation and certificate callbacks unchanged"
  Assert-True ($connectFnAst.Extent.Text -notmatch '\{\s*\$true\s*\}') "Connect-RuntimeReleaseTunnel must not synthesize an accept-all callback"

  # Behavioral witness driving the REAL Write-RuntimeReleaseDownload tunnel
  # branch (forced via child-scope Test-RuntimeReleaseUseTunnel override so
  # pwsh 7 exercises the PS 5.1-only branch too) against our loopback TLS
  # fixtures. The wrapper only substitutes thumbprint-scoped trust for the
  # PROXY certificate so target TLS is reached; it forwards production's
  # -TargetCertificateValidation and -Cancellation verbatim.
  $script:witnessRealConnectTunnel = ${function:Connect-RuntimeReleaseTunnel}
  $script:witnessProxyValidation = $proxyValidation
  $script:witnessTargetValidation = $targetValidation
  $savedEnv = @{}
  foreach ($envName in @('HTTPS_PROXY', 'https_proxy', 'NO_PROXY', 'no_proxy')) {
    $savedEnv[$envName] = [Environment]::GetEnvironmentVariable($envName)
  }
  $prodDestination = Join-Path $fixtureRoot 'production-witness-download.bin'
  try {
    # Set BOTH case spellings: Windows env vars are case-insensitive, so
    # clearing https_proxy right after setting HTTPS_PROXY deletes the value
    # on PowerShell 5.1 (proxy becomes $null and tunnel branch is skipped).
    $witnessProxyUrl = "https://proxy-user:proxy-secret@127.0.0.1:$proxyPort"
    [Environment]::SetEnvironmentVariable('HTTPS_PROXY', $witnessProxyUrl)
    [Environment]::SetEnvironmentVariable('https_proxy', $witnessProxyUrl)
    [Environment]::SetEnvironmentVariable('NO_PROXY', $null)
    [Environment]::SetEnvironmentVariable('no_proxy', $null)

    & {
      param($Witness)
      function Test-RuntimeReleaseUseTunnel {
        param($Proxy, [bool]$Bypassed, [int]$PSMajorVersion = $PSVersionTable.PSVersion.Major)
        return ($null -ne $Proxy -and -not $Bypassed -and [string]$Proxy.Address.Scheme -ceq 'https')
      }
      function Connect-RuntimeReleaseTunnel {
        param($Proxy, [Uri]$Target, $Cancellation, $ProxyCertificateValidation = $null, $TargetCertificateValidation = $null)
        $Witness.CallCount++
        $Witness.CancellationSeen = $Cancellation
        $Witness.TargetCallbackSeen = $TargetCertificateValidation
        $forwardArgs = @{
          Proxy = $Proxy
          Target = $Target
          Cancellation = $Cancellation
          ProxyCertificateValidation = $ProxyCertificateValidation
        }
        if ($null -eq $forwardArgs.ProxyCertificateValidation) { $forwardArgs.ProxyCertificateValidation = $script:witnessProxyValidation }
        if ($PSBoundParameters.ContainsKey('TargetCertificateValidation')) {
          $forwardArgs.TargetCertificateValidation = $TargetCertificateValidation
        } elseif ($Witness.TrustFixtureTargetForControl) {
          # Positive control only: isolate target trust so the witness also
          # proves the full production loop + tunnel + Body.Copy succeeds when
          # target validation is satisfied, making the negative run non-vacuous.
          $forwardArgs.TargetCertificateValidation = $script:witnessTargetValidation
        }
        return & $script:witnessRealConnectTunnel @forwardArgs
      }

      # Negative control (production as shipped): target self-signed cert must
      # be rejected by default target validation, producing no output file.
      $Witness.CallCount = 0
      $Witness.CancellationSeen = $null
      $Witness.TargetCallbackSeen = 'unset'
      $Witness.TrustFixtureTargetForControl = $false
      $prodFailed = $false
      $prodError = ''
      $prodTimer = [System.Diagnostics.Stopwatch]::StartNew()
      try {
        Write-RuntimeReleaseDownload -Uri $requestTarget -Destination $Witness.Destination -ExpectedBytes ([long]65536)
      } catch {
        $prodFailed = $true
        $prodError = [string]$_.Exception.ToString()
      } finally {
        $prodTimer.Stop()
      }
      $Witness.NegativeFailed = $prodFailed
      $Witness.NegativeError = $prodError
      $Witness.NegativeElapsedMs = $prodTimer.ElapsedMilliseconds
      Assert-True ($prodFailed) "production Write-RuntimeReleaseDownload must reject the untrusted target certificate (download SUCCEEDED -> target cert callback is disabled!)"
      Assert-True (-not [IO.File]::Exists($Witness.Destination)) "failed production download must not leave a destination payload file"
      Assert-True ($prodTimer.ElapsedMilliseconds -lt 30000) "production cert rejection must fail fast (<30s), took $($prodTimer.ElapsedMilliseconds) ms"
      Assert-True ($Witness.CallCount -eq 1) "production witness must attempt exactly one tunnel hop (got $($Witness.CallCount)); error was: $prodError"
      Assert-True ($Witness.CancellationSeen -is [Threading.CancellationToken]) "production must pass a [CancellationToken] to Connect-RuntimeReleaseTunnel"
      Assert-True ($Witness.CancellationSeen.CanBeCanceled -and $Witness.CancellationSeen -ne [Threading.CancellationToken]::None) "production must pass a real cancellable bounded token, not CancellationToken.None"
      Assert-True ($null -eq $Witness.TargetCallbackSeen) "production must not pass an override -TargetCertificateValidation callback (got: $($Witness.TargetCallbackSeen))"

      # Positive control: with thumbprint-scoped target trust supplied by the
      # test harness (only when production omitted the callback), the same
      # production function must complete the tunnel GET + exact-byte copy.
      if (-not $prodFailed) { return }
      $Witness.CallCount = 0
      $Witness.TargetCallbackSeen = 'unset'
      $Witness.TrustFixtureTargetForControl = $true
      Write-RuntimeReleaseDownload -Uri $requestTarget -Destination $Witness.Destination -ExpectedBytes ([long]65536)
      Assert-True ([IO.File]::Exists($Witness.Destination)) "positive control production download must write the payload file"
      Assert-True ((Get-ReleaseSha256 -Path $Witness.Destination) -ceq (($bodySha -replace '-', '').ToLowerInvariant())) "positive control production download must deliver the exact fixture body bytes"
    } @{
      CallCount = 0
      CancellationSeen = $null
      TargetCallbackSeen = $null
      TrustFixtureTargetForControl = $false
      Destination = $prodDestination
      NegativeFailed = $false
      NegativeError = ''
      NegativeElapsedMs = [long]0
    } | Out-Null
  } finally {
    Remove-Item -LiteralPath $prodDestination -Force -ErrorAction SilentlyContinue
    foreach ($envName in @('HTTPS_PROXY', 'https_proxy', 'NO_PROXY', 'no_proxy')) {
      [Environment]::SetEnvironmentVariable($envName, $savedEnv[$envName])
    }
  }

  Write-Host "Windows runtime transport behavior: ok"
} finally {
  $targetState.Stop = $true
  $proxyState.Stop = $true
  if ($null -ne $v6ProxyState) { $v6ProxyState.Stop = $true }
  try { $targetListener.Stop() } catch { }
  try { $proxyListener.Stop() } catch { }
  if ($null -ne $v6Listener) { try { $v6Listener.Stop() } catch { } }
  # Close tracked client/upstream sockets so runspaces parked in a read or
  # handshake unblock immediately, even after an assertion failure above.
  foreach ($state in @($targetState, $proxyState, $v6ProxyState)) {
    if ($null -eq $state) { continue }
    foreach ($key in @('Clients', 'Upstreams')) {
      if ($null -eq $state[$key]) { continue }
      foreach ($socketClient in @($state[$key])) {
        try { if ($null -ne $socketClient) { $socketClient.Dispose() } } catch { }
      }
    }
  }
  $servers = @($targetServer, $proxyServer)
  if ($null -ne $v6Server) { $servers += $v6Server }
  foreach ($server in $servers) {
    if ($null -eq $server) { continue }
    # Bounded wait: EndInvoke is called only after the async handle signals;
    # a wedged fixture runspace is Stopped and disposed rather than hanging CI.
    $completedWait = $false
    try {
      $completedWait = $server.Handle.AsyncWaitHandle.WaitOne([TimeSpan]::FromSeconds(15))
    } catch {
      $completedWait = $false
    }
    if ($completedWait) {
      try { $null = $server.PowerShell.EndInvoke($server.Handle) } catch { }
    } else {
      try { $server.PowerShell.Stop() } catch { }
    }
    try { $server.PowerShell.Dispose() } catch { }
    try { $server.Runspace.Dispose() } catch { }
  }
  foreach ($fixtureCert in @($targetCertificate, $proxyCertificate, $expiredCertificate, $wrongHostCertificate)) {
    try { if ($null -ne $fixtureCert) { $fixtureCert.Dispose() } } catch { }
  }
  Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
}
