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
        # ~737 KiB of header bytes across 90 lines: every line is under the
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
        # 150 tiny header lines exceed the proxy's own line cap. Some distro
        # CPython builds backport a 100-header count cap into
        # http.client._read_headers (vanilla 3.12 has none), which would mask
        # the proxy's missing cap on this interpreter — widen it for this
        # request so the pin exercises the proxy's cap, not the distro's.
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
        # therefore skip json.loads entirely (a 32 MiB body costs ~90ms of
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
