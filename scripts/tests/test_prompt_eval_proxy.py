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


class ProxyHardeningCapsTests(unittest.TestCase):
    def _proxy(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model",
                 "base_url": "http://127.0.0.1:9/v1"}]}}))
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


if __name__ == "__main__":
    unittest.main()
