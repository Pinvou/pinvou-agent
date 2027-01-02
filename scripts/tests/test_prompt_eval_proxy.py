"""Regression pins for model-proxy hardening: header-block caps that fail
fast with 431 before auth, the accept backlog constant, the shared upstream
opener, and the oversized-body parse skip."""

import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import socket
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[1]
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


proxy_module = load_module("proxy_caps_under_test", "prompt_eval_model_proxy.py")


def _echo_upstream(seen):
    class EchoUpstream(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args):
            pass

        def do_POST(self):
            length = int(self.headers["Content-Length"])
            seen.append(self.rfile.read(length))
            payload = json.dumps({"saw": len(seen[-1])}).encode("ascii")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    return EchoUpstream


class ProxyHardeningCapsTests(unittest.TestCase):
    def _proxy(self):
        return self._proxy_at(9)

    def _proxy_at(self, upstream_port):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model",
                 "base_url": f"http://127.0.0.1:{upstream_port}/v1"}]}}))
            with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                return proxy_module.ModelProxy(Path("unused"), home, "fixture")

    def test_honest_small_header_request_still_reaches_auth(self):
        proxy = self._proxy()
        try:
            conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=5)
            try:
                conn.request("POST", "/v1/chat/completions", body=b'{"model":"m"}', headers={
                    "Accept": "application/json",
                    "Content-Type": "application/json",
                    "Anthropic-Version": "2023-06-01",
                    "X-Custom-Trace": "t" * 512,
                    "OpenAI-Beta": "beta"})
                resp = conn.getresponse()
                resp.read()
                # No capability: the request passes the caps untouched and is
                # rejected by the auth gate as before.
                self.assertEqual(resp.status, 403)
            finally:
                conn.close()
        finally:
            proxy.close()

    def test_header_byte_flood_fails_fast_with_431(self):
        # ~721 KiB (738,360 B) of header bytes across 90 lines: every line is under the
        # stdlib per-line cap and the line count is under any stdlib count
        # cap, so only the proxy's own total-byte cap can reject it. The cap
        # must fire during parsing, pre-auth, without waiting out the 15s
        # header deadline (the deadline path closes silently with no 431).
        proxy = self._proxy()
        try:
            headers = {f"X-Bulk-{i}": "b" * 8192 for i in range(90)}
            conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=10)
            try:
                conn.request("POST", "/v1/chat/completions", headers=headers)
                resp = conn.getresponse()
                resp.read()
                self.assertEqual(resp.status, 431)
            finally:
                conn.close()
        finally:
            proxy.close()

    def test_header_line_flood_fails_fast_with_431(self):
        # 150 tiny header lines exceed the proxy's own line cap. Vanilla
        # stdlib — every modern CPython build since the cap landed upstream
        # (~3.3), not a distro backport — enforces http.client._MAXHEADERS
        # = 100 in _read_headers (append-then-check, the terminating blank
        # line included), and stdlib parse_request maps that raise to its
        # own 431 with a "Too many headers" reason during the same parse.
        # Without the neutralization below this pin would stay green even
        # with the proxy cap deleted (stdlib answers 431 at header-line
        # 101, well inside this 150-line fixture), so the widening is
        # load-bearing on every build — do not remove it.
        proxy = self._proxy()
        try:
            headers = {f"X-Flood-{i}": "a" * 60 for i in range(150)}
            conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=10)
            try:
                with patch.object(http.client, "_MAXHEADERS", 10_000,
                                  create=hasattr(http.client, "_MAXHEADERS")):
                    conn.request("POST", "/v1/chat/completions", headers=headers)
                    resp = conn.getresponse()
                    resp.read()
                self.assertEqual(resp.status, 431)
            finally:
                conn.close()
        finally:
            proxy.close()

    def test_header_line_cap_boundary_100th_passes_101st_431(self):
        # ±1 fixture for MAX_HEADER_LINES = 100; the flood pins above use
        # 150 and never touch the exact boundary. The wrapper counts the
        # request line as header line 1, so a request line + 99 header
        # lines (100 accounted) must pass the cap and fall through to the
        # auth gate (403), while the 101st accounted line (request line +
        # 100 header lines) must fail fast with 431 during parsing. Raw
        # sockets keep the accounting exact: http.client would implicitly
        # add Host (and Content-Length: 0 for a bodyless POST), shifting
        # every count by one. The VANILLA stdlib _MAXHEADERS cap (upstream
        # since ~3.3 on every modern build, not a distro backport) is
        # neutralized for the duration: it appends each line before the
        # count check, the terminating blank line included, so with exactly
        # 100 header lines len(headers) reaches 101 and stdlib answers 431
        # "Too many headers" at the same fixture count — on all builds,
        # so this widening is load-bearing everywhere and deleting it
        # re-masks a removed proxy cap. The asserted 431 reason text
        # ("Request Header Fields Too Large") is NOT itself a layer
        # discriminator: the proxy's 431 and stdlib's 431 emit the same
        # phrase in the status line from the same HTTPStatus table, and
        # stdlib's "Too many headers" reason lands only in the HTML error
        # body. The layer proof is the in-process _MAXHEADERS
        # neutralization above: with stdlib's own cap neutralized, stdlib
        # cannot answer 431 at this fixture count, so any observed 431
        # must come from the proxy cap.
        # No timing asserts: statuses only.
        proxy = self._proxy()
        try:
            with patch.object(http.client, "_MAXHEADERS", 10_000,
                              create=hasattr(http.client, "_MAXHEADERS")):
                for after_request, expected in ((99, 403), (100, 431)):
                    lines = [f"X-Edge-{i}: a\r\n".encode("ascii")
                             for i in range(after_request)]
                    wire = (b"POST /v1/chat/completions HTTP/1.1\r\n"
                            + b"".join(lines) + b"\r\n")
                    sock = socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=10)
                    try:
                        sock.sendall(wire)
                        sock.shutdown(socket.SHUT_WR)
                        line = b""
                        while b"\r\n" not in line:
                            chunk = sock.recv(4096)
                            if not chunk:
                                break
                            line += chunk
                    finally:
                        sock.close()
                    self.assertTrue(line.startswith(b"HTTP/1.1 "),
                                    "the boundary request must receive a status line")
                    self.assertEqual(
                        line.split(b" ", 2)[1], str(expected).encode(),
                        f"request line + {after_request} header lines "
                        f"({after_request + 1} accounted) must map to {expected}")
                    if expected == 431:
                        self.assertIn(b"Request Header Fields Too Large", line,
                                      "sanity check on the status line only: this "
                                      "phrase cannot distinguish the answering "
                                      "layer (both the proxy's 431 and stdlib's 431 "
                                      "emit it from the same HTTPStatus table, and "
                                      "stdlib's 'Too many headers' reason lives only "
                                      "in the HTML body) — the layer proof is the "
                                      "_MAXHEADERS neutralization above, which leaves "
                                      "stdlib unable to answer 431 at this fixture count")
        finally:
            proxy.close()

    def test_header_byte_cap_boundary_65536_passes_65537_431(self):
        # ±1 fixture for MAX_HEADER_BYTES = 64 * 1024. The wrapper counts
        # bytes only from the second accounted line onward and trips on a
        # strict `>`, so a single header line of exactly 65536 bytes
        # (including its CRLF) is accepted and the request falls through to
        # the auth gate (403), while one more header byte on the next line
        # trips the cap mid-parse with 431. The oversized REQUEST LINE is a
        # different arm (stdlib 414, pinned in followups) so the request
        # line here stays normal and the big line is the first header line.
        # Raw sockets: http.client cannot emit a header block without Host,
        # and Host's 17 bytes would break the exact-total accounting.
        proxy = self._proxy()
        try:
            exact = b"X-Pad: " + b"a" * (proxy_module.MAX_HEADER_BYTES - 9) + b"\r\n"
            self.assertEqual(len(exact), proxy_module.MAX_HEADER_BYTES)
            for extra_lines, expected in (((), 403), ((b"X-B: 1\r\n",), 431)):
                wire = (b"POST /v1/chat/completions HTTP/1.1\r\n"
                        + exact + b"".join(extra_lines) + b"\r\n")
                sock = socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=10)
                try:
                    sock.sendall(wire)
                    sock.shutdown(socket.SHUT_WR)
                    line = b""
                    while b"\r\n" not in line:
                        chunk = sock.recv(4096)
                        if not chunk:
                            break
                        line += chunk
                finally:
                    sock.close()
                self.assertTrue(line.startswith(b"HTTP/1.1 "),
                                "the boundary request must receive a status line")
                self.assertEqual(
                    line.split(b" ", 2)[1], str(expected).encode(),
                    f"{proxy_module.MAX_HEADER_BYTES + sum(map(len, extra_lines))} "
                    f"accounted header bytes must map to {expected}")
        finally:
            proxy.close()

    def test_malformed_urlsplit_target_yields_400_before_upstream(self):
        # Coverage pin, GREEN at head: forward() already maps a urlsplit
        # ValueError on the request target to a clean 400 (proxy.py claims
        # it, but no test exercised the branch). The fixture passes the
        # auth gate (valid capability), targets `http://[invalid-ipv6`
        # (bracket without match -> "Invalid IPv6 URL"), and carries no
        # Transfer-Encoding header and no Content-Length on a GET, so every
        # other 400 arm (transfer-encoding, content_length) is bypassed and
        # the exact status is the urlsplit branch marker. http.client
        # refuses to send a malformed absolute URL itself, so the request
        # line is written on a raw socket. The differential control sends a
        # parseable but unrouted path with the same credential and gets the
        # whitelist 404, proving the 400 came from the malformed-target arm
        # and not from auth or a (never contacted) upstream.
        proxy = self._proxy()
        try:
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            auth = b"Authorization: Bearer " + capability.encode("ascii") + b"\r\n"
            for target, expected in ((b"http://[invalid-ipv6", 400),
                                     (b"/v1/not-a-route", 404)):
                sock = socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=10)
                try:
                    sock.sendall(b"GET " + target + b" HTTP/1.1\r\n" + auth + b"\r\n")
                    line = b""
                    while b"\r\n" not in line:
                        chunk = sock.recv(4096)
                        if not chunk:
                            break
                        line += chunk
                finally:
                    sock.close()
                self.assertTrue(line.startswith(b"HTTP/1.1 "),
                                "the target must receive a status line")
                self.assertEqual(line.split(b" ", 2)[1], str(expected).encode(),
                                 f"target {target!r} must map to {expected}")
            self.assertEqual(proxy.wire_shapes, [],
                             "neither request may reach forwarding/upstream")
        finally:
            proxy.close()


    def test_accept_backlog_raised_from_socketserver_default(self):
        # socketserver's default request_queue_size of 5 drops SYNs once the
        # accept queue is full, so connection bursts see ~1s retransmit
        # delays before the promised instant 503. Both server classes must
        # listen with the raised named backlog.
        self.assertEqual(proxy_module.REQUEST_QUEUE_SIZE, 64)
        self.assertEqual(proxy_module.UnixHTTPServer.request_queue_size, proxy_module.REQUEST_QUEUE_SIZE)
        self.assertEqual(proxy_module.LocalHTTPServer.request_queue_size, proxy_module.REQUEST_QUEUE_SIZE)

    def _start_echo_upstream(self, seen):
        upstream = ThreadingHTTPServer(("127.0.0.1", 0), _echo_upstream(seen))
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        self.addCleanup(upstream.shutdown)
        self.addCleanup(upstream.server_close)
        return upstream

    def test_undersized_body_still_records_wire_shape(self):
        seen = []
        upstream = self._start_echo_upstream(seen)
        proxy = self._proxy_at(upstream.server_port)
        try:
            body = json.dumps({"model": "fixture-model", "temperature": 0.2,
                               "messages": [{"role": "user", "content": "hello"}]}).encode("ascii")
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=15)
            try:
                conn.request("POST", "/v1/chat/completions", body=body, headers={
                    "Authorization": "Bearer " + capability,
                    "Content-Type": "application/json"})
                resp = conn.getresponse()
                status = resp.status
                payload = resp.read()
            finally:
                conn.close()
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(payload), {"saw": len(body)})
            self.assertEqual(seen, [body])
            self.assertEqual([shape["path"] for shape in proxy.wire_shapes],
                             ["/v1/chat/completions"])
            self.assertEqual([shape["model"] for shape in proxy.wire_shapes],
                             ["fixture-model"])
        finally:
            proxy.close()

    def test_oversized_body_skips_parse_but_still_forwarded(self):
        # Above MAX_WIRE_SHAPES_BYTES the parse result is unused: the wire
        # shape gate rejects the body by length after parsing. The proxy must
        # therefore skip json.loads entirely (a ~1 MiB body — just above
        # MAX_WIRE_SHAPES_BYTES — costs ~90ms of
        # pure parse per POST), while the bytes still reach the upstream
        # untouched and no shape is recorded - exactly the old outcome.
        seen = []
        upstream = self._start_echo_upstream(seen)
        proxy = self._proxy_at(upstream.server_port)
        try:
            body = json.dumps({"model": "fixture-model", "padding":
                               "x" * (proxy_module.MAX_WIRE_SHAPES_BYTES + 4096)}).encode("ascii")
            self.assertGreater(len(body), proxy_module.MAX_WIRE_SHAPES_BYTES)
            real_loads = proxy_module.json.loads
            loads_calls = []

            def counting_loads(*args, **kwargs):
                loads_calls.append(args)
                return real_loads(*args, **kwargs)

            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            with patch.object(proxy_module.json, "loads", counting_loads):
                conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=30)
                try:
                    conn.request("POST", "/v1/chat/completions", body=body, headers={
                        "Authorization": "Bearer " + capability,
                        "Content-Type": "application/json"})
                    resp = conn.getresponse()
                    status = resp.status
                    payload = resp.read()
                finally:
                    conn.close()
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(payload), {"saw": len(body)})
            self.assertEqual(seen, [body])
            self.assertEqual(proxy.wire_shapes, [])
            self.assertEqual(len(loads_calls), 0,
                             "an over-cap body must not be json.parsed at all")
        finally:
            proxy.close()

    def test_upstream_opener_built_once_across_requests(self):
        # forward() built a fresh opener (plus handler classes and the HTTPS
        # context) per request: ~11 ms of avoidable allocation per model call.
        # The shared opener must be constructed once and reused; handler
        # state stays per-call, so nothing leaks between requests.
        proxy = self._proxy()
        real_builder = proxy_module.build_opener
        builds = []

        def counting_builder(*args, **kwargs):
            builds.append(args)
            return real_builder(*args, **kwargs)

        try:
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            with patch.object(proxy_module, "build_opener", side_effect=counting_builder):
                for _ in range(2):
                    conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=5)
                    try:
                        conn.request("GET", "/v1/models",
                                     headers={"Authorization": "Bearer " + capability})
                        resp = conn.getresponse()
                        resp.read()
                        # Upstream port 9 refuses: the 502 mapping must hold.
                        self.assertEqual(resp.status, 502)
                    finally:
                        conn.close()
            self.assertEqual(len(builds), 1,
                             "the upstream opener must be built once, not per request")
        finally:
            proxy.close()


if __name__ == "__main__":
    unittest.main()
