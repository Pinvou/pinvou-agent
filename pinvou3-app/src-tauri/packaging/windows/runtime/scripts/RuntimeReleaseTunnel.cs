using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Text;
using System.Threading;

// Compatible with Windows PowerShell 5.1/.NET Framework. ServicePointManager
// cannot route HttpClient through an https-scheme WebProxy ("does not support
// proxies with the https scheme"), so an operator's advertised TLS-to-proxy
// HTTPS_PROXY passes every manifest check and then fails at the first fetch.
// Connect performs TLS with the proxy itself, issues CONNECT to the target
// authority, and performs TLS with the target across the tunnel; SendRequest
// speaks one HTTP/1.1 GET over the authenticated channel and the locked body
// is copied from BodyStream by RuntimeReleaseBody.cs. Certificate validation
// uses the SslStream defaults (chain + name) unless the caller passes an
// explicit callback; the shipped entry points pass none, so only an in-process
// fixture can narrow validation. Header reads are bounded, and cancellation
// follows the Body pattern: a managed dispose callback unblocks synchronous
// reads because a timer thread must never invoke a PowerShell scriptblock
// without a runspace.
namespace Pinvou.RuntimeRelease
{
    public sealed class Tunnel : IDisposable
    {
        private const int HeadLimitBytes = 64 * 1024;

        private readonly TcpClient connection;
        private readonly SslStream targetStream;

        private Tunnel(TcpClient connection, SslStream targetStream)
        {
            this.connection = connection;
            this.targetStream = targetStream;
        }

        public static Tunnel Connect(string proxyHost, int proxyPort,
                                     string targetHost, int targetPort,
                                     string proxyUser, string proxySecret,
                                     CancellationToken cancellation,
                                     RemoteCertificateValidationCallback proxyValidation,
                                     RemoteCertificateValidationCallback targetValidation)
        {
            if (string.IsNullOrEmpty(proxyHost) || string.IsNullOrEmpty(targetHost))
                throw new ArgumentException("The Release proxy and target endpoints must be named.");
            cancellation.ThrowIfCancellationRequested();
            string connectHost = proxyHost.Trim('[', ']');
            IPAddress literalAddress;
            IPAddress[] candidates;
            if (IPAddress.TryParse(connectHost, out literalAddress))
                candidates = new IPAddress[] { literalAddress };
            else
                candidates = Dns.GetHostAddresses(connectHost);
            if (candidates == null || candidates.Length == 0)
                throw new IOException("The Release proxy host resolved to no IP addresses: " + connectHost);

            TcpClient connection = null;
            // Reassigned as each layer opens: the one registration always
            // disposes the newest layer, so a blocked connect or handshake
            // aborts when the token fires. After success the registration is
            // gone (using), and Body.Copy registers its own dispose on the
            // same token for the body phase.
            IDisposable guard = null;
            SslStream proxyTls = null;
            SslStream targetTls = null;
            bool succeeded = false;
            try
            {
                using (cancellation.Register(delegate
                {
                    try { if (guard != null) guard.Dispose(); }
                    catch { /* Cancellation remains a failure even if close fails. */ }
                }))
                {
                    // A parameterless TcpClient() is IPv4-only on .NET Framework;
                    // construct per address family so IPv6 proxies connect too.
                    SocketException lastConnectError = null;
                    for (int index = 0; index < candidates.Length; index++)
                    {
                        cancellation.ThrowIfCancellationRequested();
                        TcpClient candidate = new TcpClient(candidates[index].AddressFamily);
                        guard = candidate;
                        try
                        {
                            candidate.Connect(candidates[index], proxyPort);
                            connection = candidate;
                            break;
                        }
                        catch (SocketException ex)
                        {
                            try { candidate.Dispose(); } catch { }
                            cancellation.ThrowIfCancellationRequested();
                            lastConnectError = ex;
                        }
                    }
                    if (connection == null)
                    {
                        if (lastConnectError != null) throw lastConnectError;
                        throw new IOException("The Release proxy connection did not open.");
                    }
                    proxyTls = new SslStream(connection.GetStream(), false, proxyValidation);
                    guard = proxyTls;
                    proxyTls.AuthenticateAsClient(connectHost, null, SslProtocols.Tls12, false);
                    WriteAscii(proxyTls, BuildConnectRequest(targetHost, targetPort, proxyUser, proxySecret));
                    string connectHead = ReadHead(proxyTls, cancellation);
                    int code = ParseStatusCode(connectHead);
                    if (code < 200 || code >= 300)
                    {
                        if (code == 407)
                            throw new IOException(Build407Message(connectHead));
                        throw new IOException("The Release proxy refused CONNECT with HTTP " + code.ToString(CultureInfo.InvariantCulture) + ".");
                    }
                    // leaveOpen false: disposing the target stream releases the
                    // proxy stream and the socket with it.
                    targetTls = new SslStream(proxyTls, false, targetValidation);
                    guard = targetTls;
                    targetTls.AuthenticateAsClient(targetHost, null, SslProtocols.Tls12, false);
                    succeeded = true;
                    return new Tunnel(connection, targetTls);
                }
            }
            catch (ObjectDisposedException)
            {
                cancellation.ThrowIfCancellationRequested();
                throw;
            }
            catch (IOException)
            {
                cancellation.ThrowIfCancellationRequested();
                throw;
            }
            catch (SocketException)
            {
                cancellation.ThrowIfCancellationRequested();
                throw;
            }
            finally
            {
                if (!succeeded)
                {
                    if (targetTls != null) { try { targetTls.Dispose(); } catch { } }
                    if (proxyTls != null) { try { proxyTls.Dispose(); } catch { } }
                    if (connection != null) { try { connection.Close(); } catch { } }
                }
            }
        }

        // Sends one GET and consumes the response head. The body starts at the
        // current position of BodyStream; Content-Length is reported so the
        // caller can cross-check the locked size like the HttpClient branch.
        public int SendRequest(Uri target, string userAgent, CancellationToken cancellation)
        {
            if (target == null)
                throw new ArgumentNullException("target");
            cancellation.ThrowIfCancellationRequested();
            StringBuilder builder = new StringBuilder();
            builder.Append("GET ").Append(target.PathAndQuery).Append(" HTTP/1.1\r\n");
            builder.Append("Host: ").Append(target.IsDefaultPort
                ? target.Host
                : target.Host + ":" + target.Port.ToString(CultureInfo.InvariantCulture))
                .Append("\r\n");
            builder.Append("User-Agent: ")
                .Append((userAgent ?? "pinvou-windows-runtime/1").Replace("\r", "").Replace("\n", ""))
                .Append("\r\n");
            // The locked byte count closes the read: Body.Copy requires
            // exactly the locked bytes, so a server that closes early fails
            // the transfer like it does on HttpClient (an over-sending server
            // is caught while the lock is still open; trailing bytes after it
            // is satisfied are ignored so a keep-alive endpoint cannot park
            // the copy on the probe).
            builder.Append("Connection: close\r\n");
            builder.Append("\r\n");
            // Connect's cancellation registration has ended by the time
            // SendRequest runs, and Body.Copy's starts after the head. The
            // write and the header read below are synchronous: a
            // target that stalls (or never answers) would park the blocked
            // read far past the per-hop deadline, because the token check
            // between bytes cannot fire while no byte arrives. Register the
            // same managed dispose callback for the whole request/head phase
            // (the timer thread disposes the transport; a scriptblock must
            // never run without a runspace): cancellation closes the stream,
            // which unblocks the parked read immediately.
            IDisposable guard = targetStream;
            try
            {
                using (cancellation.Register(delegate
                {
                    try { guard.Dispose(); }
                    catch { /* Cancellation remains a failure even if close fails. */ }
                }))
                {
                    WriteAscii(targetStream, builder.ToString());
                    string head = ReadHead(targetStream, cancellation);
                    return ParseResponseHead(head);
                }
            }
            catch (ObjectDisposedException)
            {
                // The disposal above (or a hop-boundary dispose) closed the
                // transport mid-read: report cancellation when the token
                // fired, and rethrow the disposal failure otherwise.
                cancellation.ThrowIfCancellationRequested();
                throw;
            }
            catch (IOException)
            {
                cancellation.ThrowIfCancellationRequested();
                throw;
            }
        }

        private int ParseResponseHead(string head)
        {
            // Parse status before applying body-framing restrictions: 3xx
            // redirects and 4xx/5xx error pages commonly arrive chunked and
            // their bodies are never copied, so status dispatch must surface
            // their real status/Location instead of a chunked-body exception.
            int statusCode = ParseStatusCode(head);
            string[] lines = head.Split('\n');
            Dictionary<string, string> parsedHeaders = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
            string lastHeaderKey = null;
            long? parsedLength = null;
            bool hasTransferEncoding = false;
            int transferEncodingHeaders = 0;
            for (int index = 1; index < lines.Length; index++)
            {
                string line = lines[index].TrimEnd('\r');
                if (line.Length == 0)
                    continue;
                if (line[0] == ' ' || line[0] == '\t')
                {
                    // Obs-fold continuation: append to the header above.
                    if (lastHeaderKey != null)
                        parsedHeaders[lastHeaderKey] = (parsedHeaders[lastHeaderKey] + " " + line.Trim());
                    continue;
                }
                int separator = line.IndexOf(':');
                if (separator <= 0)
                    continue;
                string name = line.Substring(0, separator).Trim();
                string value = line.Substring(separator + 1).Trim();
                if (name.Equals("Transfer-Encoding", StringComparison.OrdinalIgnoreCase))
                {
                    // Never overwrite a previous Transfer-Encoding line:
                    // chunked followed by identity must not collapse to
                    // identity. Combine values and count header lines so
                    // duplicates are rejected for body-carrying responses.
                    if (hasTransferEncoding)
                        parsedHeaders["Transfer-Encoding"] = parsedHeaders["Transfer-Encoding"] + ", " + value;
                    else
                        parsedHeaders["Transfer-Encoding"] = value;
                    hasTransferEncoding = true;
                    transferEncodingHeaders++;
                    lastHeaderKey = "Transfer-Encoding";
                    continue;
                }
                parsedHeaders[name] = value;
                lastHeaderKey = name;
                if (name.Equals("Content-Length", StringComparison.OrdinalIgnoreCase))
                {
                    // RFC 7230 Content-Length is 1*DIGIT. Malformed values
                    // (including signs/overflow) must fail closed, never
                    // silently become an unchecked null length.
                    long parsed;
                    if (!long.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out parsed) || parsed < 0)
                        throw new IOException("The Release response carries a malformed Content-Length header.");
                    if (parsedLength.HasValue && parsedLength.Value != parsed)
                        throw new IOException("The Release response carries conflicting Content-Length headers.");
                    parsedLength = parsed;
                }
            }
            if (statusCode == 200)
            {
                // The tunnel reads a 200 body raw after the head: it cannot
                // dechunk. A chunked (or multiply encoded) 200 body would be
                // copied verbatim (chunk size lines corrupting the locked
                // bytes) or mis-framed; fail closed instead of silently
                // corrupting the transfer. Only a single identity encoding
                // (no framing change) is decodable by this transport, and
                // multiple TE headers/values or TE+CL ambiguity are refused.
                if (hasTransferEncoding)
                {
                    string transferEncoding = parsedHeaders["Transfer-Encoding"];
                    if (transferEncodingHeaders > 1 ||
                        transferEncoding.IndexOf(',') >= 0 ||
                        !transferEncoding.Equals("identity", StringComparison.OrdinalIgnoreCase))
                        throw new IOException("The Release response uses Transfer-Encoding (" + transferEncoding + "), which the manual tunnel cannot decode; the endpoint must return a single identity Transfer-Encoding and plain Content-Length response.");
                    if (parsedLength.HasValue)
                        throw new IOException("The Release response combines Transfer-Encoding with Content-Length, which the manual tunnel refuses as ambiguous framing.");
                }
            }
            Headers = parsedHeaders;
            ContentLength = parsedLength;
            return statusCode;
        }

        public IDictionary<string, string> Headers { get; private set; }

        public long? ContentLength { get; private set; }

        public Stream BodyStream
        {
            get { return targetStream; }
        }

        public void Dispose()
        {
            // Disposing the target stream also releases the proxy stream and
            // the socket (leaveOpen false); the client close is belt and
            // braces for the cases where the handshake never finished.
            try { targetStream.Dispose(); } catch { }
            try { connection.Close(); } catch { }
        }

        private static string BuildConnectRequest(string targetHost, int targetPort,
                                                  string proxyUser, string proxySecret)
        {
            StringBuilder builder = new StringBuilder();
            // Callers hand over the DnsSafeHost form (brackets stripped) so the
            // TCP connect and the SNI name above stay valid for IPv6 literals;
            // the CONNECT authority-form and the inner GET's Host header still
            // require brackets for an IPv6 literal, so restore them here.
            string host = targetHost.Trim('[', ']');
            string authority = (host.IndexOf(':') >= 0 ? "[" + host + "]" : host)
                + ":" + targetPort.ToString(CultureInfo.InvariantCulture);
            builder.Append("CONNECT ").Append(authority).Append(" HTTP/1.1\r\n");
            builder.Append("Host: ").Append(authority).Append("\r\n");
            if (!string.IsNullOrEmpty(proxyUser))
            {
                // The proxy hop carries its own Basic credentials; the
                // tunneled request itself stays anonymous exactly like the
                // HttpClient branch.
                string raw = proxyUser + ":" + (proxySecret ?? "");
                builder.Append("Proxy-Authorization: Basic ")
                    .Append(Convert.ToBase64String(Encoding.UTF8.GetBytes(raw)))
                    .Append("\r\n");
            }
            builder.Append("\r\n");
            return builder.ToString();
        }

        // Reports only Proxy-Authenticate scheme tokens (never realm text or
        // credentials) so a 407 explains why the tunnel could not authenticate.
        private static string Build407Message(string head)
        {
            List<string> schemes = new List<string>();
            string[] lines = head.Split('\n');
            for (int index = 1; index < lines.Length; index++)
            {
                string line = lines[index].TrimEnd('\r');
                int separator = line.IndexOf(':');
                if (separator <= 0) continue;
                if (!line.Substring(0, separator).Trim().Equals("Proxy-Authenticate", StringComparison.OrdinalIgnoreCase))
                    continue;
                string value = line.Substring(separator + 1).Trim();
                int start = 0;
                while (start < value.Length && (value[start] == ' ' || value[start] == '\t' || value[start] == ',')) start++;
                int end = start;
                while (end < value.Length &&
                       ((value[end] >= 'A' && value[end] <= 'Z') || (value[end] >= 'a' && value[end] <= 'z') ||
                        (value[end] >= '0' && value[end] <= '9') || value[end] == '-')) end++;
                int count = end - start;
                if (count <= 0 || count > 32) continue;
                string token = value.Substring(start, count);
                bool duplicate = false;
                for (int i = 0; i < schemes.Count; i++)
                    if (schemes[i].Equals(token, StringComparison.OrdinalIgnoreCase)) { duplicate = true; break; }
                if (!duplicate && schemes.Count < 8) schemes.Add(token);
            }
            string message = "The Release proxy refused CONNECT with HTTP 407. Proxy-Authenticate schemes: "
                + (schemes.Count > 0 ? string.Join(", ", schemes.ToArray()) : "unspecified") + ".";
            bool hasNonBasic = schemes.Count == 0;
            for (int i = 0; i < schemes.Count; i++)
                if (!schemes[i].Equals("Basic", StringComparison.OrdinalIgnoreCase)) hasNonBasic = true;
            if (hasNonBasic)
                message += " The manual tunnel supports Basic proxy authentication only; use an HTTP proxy or pwsh 7+ for non-Basic proxy authentication.";
            return message;
        }

        private static void WriteAscii(Stream stream, string content)
        {
            byte[] bytes = Encoding.ASCII.GetBytes(content);
            stream.Write(bytes, 0, bytes.Length);
            stream.Flush();
        }

        // Reads one byte at a time up to the terminator: SslStream buffers the
        // record internally, so this stays off the socket while the head is
        // bounded by the cap. Reading ahead in chunks would pull body bytes
        // out of the SslStream with no way to push them back (BodyStream is
        // this same stream), so the read pattern must stay byte-wise. The
        // previous version also rebuilt and re-scanned the whole head string
        // for every byte (builder.ToString() + EndsWith per byte: quadratic
        // churn, ~4 GiB of cumulative copies for a 64 KiB head); a fixed
        // buffer plus a rolling terminator match keeps the identical bound
        // and read pattern at linear cost, and the string is built once.
        private static string ReadHead(Stream stream, CancellationToken cancellation)
        {
            byte[] bytes = new byte[HeadLimitBytes];
            int length = 0;
            int matched = 0; // Trailing bytes of "\r\n\r\n" matched so far.
            while (true)
            {
                cancellation.ThrowIfCancellationRequested();
                if (length >= HeadLimitBytes)
                    throw new IOException("The Release response head exceeds the " + HeadLimitBytes.ToString(CultureInfo.InvariantCulture) + "-byte bound.");
                int value = stream.ReadByte();
                if (value < 0)
                    throw new IOException("The Release endpoint closed the connection before the response head completed.");
                bytes[length++] = (byte)value;
                int expected = (matched == 0 || matched == 2) ? 13 : 10;
                matched = (value == expected) ? matched + 1 : (value == 13 ? 1 : 0);
                if (matched == 4)
                {
                    char[] chars = new char[length];
                    for (int index = 0; index < length; index++)
                        chars[index] = (char)bytes[index];
                    return new string(chars);
                }
            }
        }

        private static int ParseStatusCode(string head)
        {
            string statusLine = head.Split('\n')[0].TrimEnd('\r');
            if (!statusLine.StartsWith("HTTP/", StringComparison.Ordinal))
                throw new IOException("The Release endpoint sent a malformed status line: " + statusLine);
            string[] parts = statusLine.Split(' ');
            int code;
            if (parts.Length < 2 || !int.TryParse(parts[1], NumberStyles.Integer, CultureInfo.InvariantCulture, out code))
                throw new IOException("The Release endpoint sent a malformed status code: " + statusLine);
            return code;
        }
    }
}
