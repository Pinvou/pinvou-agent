"""Credential-isolating pass-through for real configured model routes.

Real credentials stay in this trusted host process. The agent namespace receives
only a temporary proxy capability. No model responses are generated or mocked.
"""

import copy
import hmac
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import select
import socket
import socketserver
import subprocess
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPHandler, HTTPRedirectHandler, HTTPSHandler, Request, build_opener


MAX_PROXY_BODY_BYTES = 32 * 1024 * 1024
MAX_WIRE_SHAPES = 256
MAX_WIRE_SHAPES_BYTES = 1024 * 1024
MAX_PROXY_CONCURRENCY = 16
HANDLER_TIMEOUT_SECONDS = 3
BODY_READ_DEADLINE_SECONDS = 15
OVERLOAD_RESPONSE = (b"HTTP/1.1 503 Service Unavailable\r\n"
                     b"Content-Length: 0\r\nConnection: close\r\n\r\n")
MAX_OVERLOAD_DRAIN_WORKERS = 4
PUBLIC_PARAMETERS = frozenset({
    "model", "stream", "temperature", "top_p", "top_k", "max_tokens",
    "max_completion_tokens", "reasoning_effort", "thinking", "enable_thinking",
    "chat_template_kwargs", "presence_penalty", "frequency_penalty", "seed",
    "tool_choice", "parallel_tool_calls",
})


def drain_socket_bounded(sock, budget):
    """Drain arriving bytes before close so the peer sees a clean FIN, not RST.

    Closing a socket with unread bytes in the kernel receive queue emits TCP
    RST, which can discard a queued rejection response before the peer reads it.
    """
    try:
        sock.setblocking(False)
        deadline = time.monotonic() + budget
        while True:
            now = time.monotonic()
            if now >= deadline:
                break
            ready, _, _ = select.select([sock], [], [], min(0.05, deadline - now))
            if not ready:
                break
            if not sock.recv(65536):
                break
    except OSError:
        pass
    finally:
        try:
            sock.setblocking(True)
        except OSError:
            pass


class BoundedThreadingMixIn:
    """Threading server mixin with a hard cap on concurrently handled request
    threads. Rejected connections receive a clean 503 and are closed instead
    of spawning an unbounded number of handler threads."""

    daemon_threads = True

    def __init__(self, *args, **kwargs):
        self._handler_slots = threading.BoundedSemaphore(MAX_PROXY_CONCURRENCY)
        self._overload_drainers = threading.BoundedSemaphore(MAX_OVERLOAD_DRAIN_WORKERS)
        super().__init__(*args, **kwargs)

    def _close_overloaded_request(self, request):
        try:
            try:
                request.sendall(OVERLOAD_RESPONSE)
            except OSError:
                pass
            drain_socket_bounded(request, budget=0.5)
        finally:
            try:
                self.shutdown_request(request)
            finally:
                self._overload_drainers.release()

    def process_request(self, request, client_address):
        if not self._handler_slots.acquire(blocking=False):
            # Never run a multi-hundred-ms drain on the single accept loop:
            # many rejected tricklers would serialize accept() for all clients.
            # Offload drain to a small bounded set of worker threads instead.
            if not self._overload_drainers.acquire(blocking=False):
                try:
                    request.sendall(OVERLOAD_RESPONSE)
                except OSError:
                    pass
                self.shutdown_request(request)
                return
            try:
                threading.Thread(target=self._close_overloaded_request,
                                 args=(request,), daemon=True).start()
            except BaseException:
                self._overload_drainers.release()
                try:
                    request.sendall(OVERLOAD_RESPONSE)
                except OSError:
                    pass
                self.shutdown_request(request)
            return
        thread = threading.Thread(target=self._process_bounded_request,
                                  args=(request, client_address))
        thread.daemon = self.daemon_threads
        try:
            thread.start()
        except BaseException:
            self._handler_slots.release()
            self.shutdown_request(request)
            raise

    def _process_bounded_request(self, request, client_address):
        try:
            try:
                self.finish_request(request, client_address)
            except Exception:
                self.handle_error(request, client_address)
            finally:
                self.shutdown_request(request)
        finally:
            self._handler_slots.release()


class UnixHTTPServer(BoundedThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


class LocalHTTPServer(BoundedThreadingMixIn, ThreadingHTTPServer):
    daemon_threads = True


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def resolve_key(cli, home_template, model_id):
    env = dict(os.environ, PINVOU3_HOME=str(home_template))
    result = subprocess.run([str(cli), "--output", "json", "models", "show", model_id, "--reveal-key"],
                            env=env, capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError("configured model credential resolution failed")
    result = json.loads(result.stdout)
    key = result.get("api_key")
    if not key:
        raise RuntimeError("configured model credential is unavailable")
    return key


def scrub(value):
    if isinstance(value, dict):
        redacted = {"api_key", "apikey", "password", "access_token", "refresh_token",
                    "secret", "authorization", "client_secret"}
        omitted = {"credential_ref", "credential_state", "credential_action", "has_secret"}
        cleaned = {}
        for key, item in value.items():
            normalized = str(key).lower().replace("-", "_")
            if normalized in omitted:
                continue
            if (normalized in redacted or normalized.endswith("_api_key")
                    or normalized.replace("_", "") == "clientsecret"):
                cleaned[key] = ""
            else:
                cleaned[key] = scrub(item)
        return cleaned
    if isinstance(value, list):
        return [scrub(v) for v in value]
    return value


class ModelProxy:
    def __init__(self, cli, home_template, model_id, socket_path=None):
        config = json.loads((home_template / "settings.json").read_text(encoding="utf-8"))
        profile = next(p for p in config["advanced"]["saved_models"] if p["id"] == model_id)
        # 稳定模型身份（resume 冻结用）：在 scrub/本地端点覆写之前从活设置
        # 原始 profile 提取路由口径字段。绝不含凭据值（api_key/secret），
        # 也绝不含每进程铸造的能力令牌——那些进指纹会让跨进程 resume 永远
        # 失败，同时让指纹对真实上游漂移失明。
        self.model_identity = {
            "id": profile.get("id"),
            "model": profile.get("model"),
            "preset": profile.get("preset"),
            "base_url": profile["base_url"].rstrip("/"),
            "endpoint_mode": profile.get("endpoint_mode"),
            "credential_ref": profile.get("credential_ref"),
        }
        self._key = resolve_key(cli, home_template, model_id)
        self._capability = secrets.token_urlsafe(32)
        base_url = profile["base_url"].rstrip("/")
        if urlsplit(base_url).scheme not in {"http", "https"}:
            raise ValueError("unsupported configured model transport")
        owner = self
        self.wire_shapes = []
        self.wire_shapes_truncated = False
        self._wire_shapes_bytes = 0
        self._wire_shape_sizes = []
        self._wire_shapes_lock = threading.Lock()

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            timeout = HANDLER_TIMEOUT_SECONDS

            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.forward()

            def do_POST(self):
                self.forward()

            def reject(self, code):
                self.close_connection = True
                try:
                    self.send_error(code)
                    self.wfile.flush()
                except OSError:
                    pass
                # Runs on a handler thread (never the accept loop): drain unread
                # request bytes so clients receive the HTTP status before FIN.
                drain_socket_bounded(self.connection, budget=0.1 if code == 408 else 0.3)

            def content_length(self):
                if self.headers.get_all("Transfer-Encoding"):
                    return None, 400
                values = self.headers.get_all("Content-Length")
                if values is None or len(values) != 1:
                    return None, 400
                raw = values[0]
                if not isinstance(raw, str) or re.fullmatch(r"[0-9]+", raw) is None:
                    return None, 400
                stripped = raw.lstrip("0") or "0"
                if len(stripped) > len(str(MAX_PROXY_BODY_BYTES)):
                    return None, 413
                length = int(stripped)
                if length > MAX_PROXY_BODY_BYTES:
                    return None, 413
                return length, 200

            def forward(self):
                # compare_digest 的 str 形态要求两侧均为纯 ASCII：http.client
                # 允许 latin-1 可编码的头部值，非 ASCII 直接 TypeError 会让
                # 处理线程裸崩、连接硬断而非干净 403（round-h 评审 P3）。
                auth = self.headers.get("Authorization", "")
                if not hmac.compare_digest(auth.encode("utf-8", "surrogatepass"),
                                           ("Bearer " + owner._capability).encode()):
                    self.reject(403)
                    return
                path = urlsplit(self.path).path
                if path not in {"/v1/chat/completions", "/v1/models", "/v1/responses"}:
                    self.reject(404)
                    return
                if self.headers.get_all("Transfer-Encoding"):
                    self.reject(400)
                    return
                body = None
                if self.command == "POST":
                    length, status = self.content_length()
                    if length is None:
                        self.reject(status)
                        return
                    deadline = time.monotonic() + BODY_READ_DEADLINE_SECONDS
                    handler_timeout = self.timeout if self.timeout is not None else HANDLER_TIMEOUT_SECONDS
                    chunks = []
                    remaining = length
                    try:
                        while remaining:
                            budget = deadline - time.monotonic()
                            if budget <= 0:
                                self.reject(408)
                                return
                            self.connection.settimeout(min(handler_timeout, budget))
                            # read1 performs at most one underlying recv so a
                            # slow drip cannot loop inside BufferedReader past
                            # the wall-clock deadline.
                            chunk = self.rfile.read1(min(65536, remaining))
                            if not chunk:
                                self.reject(400)
                                return
                            chunks.append(chunk)
                            remaining -= len(chunk)
                        body = b"".join(chunks)
                    except (TimeoutError, socket.timeout, OSError):
                        self.reject(408)
                        return
                    finally:
                        try:
                            self.connection.settimeout(handler_timeout)
                        except OSError:
                            pass
                if body:
                    try:
                        payload = json.loads(body)
                    except (ValueError, RecursionError):
                        payload = None
                    # 合法 JSON 但非对象（[...]/42/null）按不可解析体处理：
                    # 只跳过 wire shape 记录、照常转发。payload.get 在非字典
                    # 上抛 AttributeError 会裸崩处理线程——round-c 给 extra_api
                    # 加过同类非字典守卫，代理的记录点是同一类的遗漏（round-h 评审 P3）。
                    if isinstance(payload, dict) and len(body) <= MAX_WIRE_SHAPES_BYTES:
                        owner.record_wire_shape(path, payload)
                # Forward protocol negotiation only; arbitrary client headers
                # must not carry cookies or alternate credentials upstream.
                headers = {k: v for k, v in self.headers.items() if k.lower() in {
                    "accept", "content-type", "anthropic-version", "anthropic-beta", "openai-beta"}}
                headers["Authorization"] = "Bearer " + owner._key
                headers["Accept-Encoding"] = "identity"
                request = Request(base_url + path[len("/v1"):], data=body, headers=headers, method=self.command)
                finished = threading.Event()
                connections = []
                responses = []

                def connection_factory(kind):
                    def create(*args, **kwargs):
                        connection = kind(*args, **kwargs)
                        connections.append(connection)
                        return connection
                    return create

                class ForwardHTTP(HTTPHandler):
                    def http_open(self, req):
                        return self.do_open(connection_factory(http.client.HTTPConnection), req)

                class ForwardHTTPS(HTTPSHandler):
                    def https_open(self, req):
                        return self.do_open(connection_factory(http.client.HTTPSConnection), req, context=self._context)

                def cancel_on_disconnect():
                    disconnected = False
                    while not finished.wait(.1):
                        if not disconnected:
                            try:
                                ready, _, _ = select.select([self.connection], [], [], 0)
                                disconnected = bool(ready) and not self.connection.recv(1, socket.MSG_PEEK)
                            except OSError:
                                disconnected = True
                        if disconnected:
                            for response in list(responses):
                                stream = getattr(response, "fp", None)
                                raw = getattr(stream, "raw", None)
                                active_socket = getattr(raw, "_sock", None)
                                if active_socket is not None:
                                    try:
                                        active_socket.shutdown(socket.SHUT_RDWR)
                                    except OSError:
                                        pass
                            for connection in list(connections):
                                if connection.sock is not None:
                                    try:
                                        connection.sock.shutdown(socket.SHUT_RDWR)
                                    except OSError:
                                        pass
                                connection.close()

                threading.Thread(target=cancel_on_disconnect, daemon=True).start()
                try:
                    try:
                        response = build_opener(NoRedirect(), ForwardHTTP(), ForwardHTTPS()).open(request, timeout=240)
                    except HTTPError as error:
                        response = error
                    except (OSError, URLError, http.client.HTTPException):
                        # 上游在响应开始前失败（连接拒绝/重置/RemoteDisconnected）：
                        # 客户端还连着、头部尚未发出，可交付干净的 502。若落到
                        # 外层 ConnectionResetError 裸 return，沙箱内 agent 会挂
                        # 到自身超时（评审 P2：RemoteDisconnected 兼具
                        # ConnectionResetError 与 HTTPException 双重身份）。
                        self.close_connection = True
                        try:
                            self.send_error(502, "configured model transport unavailable")
                        except OSError:
                            pass
                        return
                    responses.append(response)
                    with response:
                        self.send_response_only(response.code)
                        for name, value in response.headers.items():
                            if name.lower() not in {"connection", "content-length", "transfer-encoding", "authorization", "proxy-authorization"}:
                                self.send_header(name, value)
                        self.send_header("Transfer-Encoding", "chunked")
                        self.end_headers()
                        reader = getattr(response, "read1", response.read)
                        while True:
                            try:
                                chunk = reader(65536)
                            except (ConnectionResetError, http.client.HTTPException):
                                # 上游流式中途断连/重置/截断（IncompleteRead 等不是
                                # OSError 子类）：不在此捕获会穿透到
                                # socketserver.handle_error 打印堆栈且无任何交代。
                                # 块状体内补写的 502 行客户端解析为畸形块、回合
                                # 响亮失败——好过静默挂到自身超时。
                                self.close_connection = True
                                try:
                                    self.send_error(502, "configured model transport unavailable")
                                except OSError:
                                    pass
                                return
                            if not chunk:
                                break
                            self.wfile.write(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
                            self.wfile.flush()
                        self.wfile.write(b"0\r\n\r\n")
                        self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError):
                    return  # 客户端写侧断开：无处可回 502
                except (OSError, URLError, http.client.HTTPException):
                    self.close_connection = True
                    try:
                        self.send_error(502, "configured model transport unavailable")
                    except OSError:
                        pass
                finally:
                    finished.set()

        self.socket_path = socket_path
        if socket_path is not None:
            if socket_path.exists():
                if not socket_path.is_socket():
                    raise RuntimeError("proxy socket path is not a socket")
                socket_path.unlink()

            self.server = UnixHTTPServer(str(socket_path), Handler)
            socket_path.chmod(0o600)
            local_endpoint = "http://127.0.0.1:18000/v1"
        else:
            self.server = LocalHTTPServer(("127.0.0.1", 0), Handler)
            local_endpoint = f"http://127.0.0.1:{self.server.server_port}/v1"
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        # Clone routing/sampling fields but replace credentials and transport.
        # The original key and endpoint are never persisted into agent-visible state.
        clean = scrub(copy.deepcopy(config))
        selected = scrub(copy.deepcopy(profile))
        selected["base_url"] = local_endpoint
        selected["api_key"] = self._capability
        clean["advanced"]["saved_models"] = [selected]
        clean["advanced"]["active_model_id"] = model_id
        clean["advanced"]["custom_base_url"] = local_endpoint
        self.settings = clean

    def record_wire_shape(self, path, payload):
        shape = {"path": path, "model": payload.get("model"),
                 "parameters": {k: v for k, v in payload.items() if k in PUBLIC_PARAMETERS}}
        try:
            size = len(json.dumps(shape, ensure_ascii=False).encode("utf-8")) + 2
        except (TypeError, ValueError, RecursionError):
            size = MAX_WIRE_SHAPES_BYTES + 1
        marker = {"truncated": True, "reason": "wire_shape_limit"}
        marker_size = len(json.dumps(marker, ensure_ascii=False).encode("utf-8")) + 2
        with self._wire_shapes_lock:
            if (len(self.wire_shapes) < MAX_WIRE_SHAPES
                    and 2 + self._wire_shapes_bytes + size <= MAX_WIRE_SHAPES_BYTES):
                self.wire_shapes.append(shape)
                self._wire_shape_sizes.append(size)
                self._wire_shapes_bytes += size
                return
            self.wire_shapes_truncated = True
            if any(isinstance(entry, dict) and entry.get("truncated") is True
                   for entry in self.wire_shapes):
                return
            if marker_size > MAX_WIRE_SHAPES_BYTES:
                return
            if len(self.wire_shapes) >= MAX_WIRE_SHAPES:
                self.wire_shapes.pop()
                self._wire_shapes_bytes -= self._wire_shape_sizes.pop()
            while self.wire_shapes and 2 + self._wire_shapes_bytes + marker_size > MAX_WIRE_SHAPES_BYTES:
                self.wire_shapes.pop()
                self._wire_shapes_bytes -= self._wire_shape_sizes.pop()
            self.wire_shapes.append(marker)
            self._wire_shape_sizes.append(marker_size)
            self._wire_shapes_bytes += marker_size

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        if self.socket_path is not None:
            self.socket_path.unlink(missing_ok=True)
