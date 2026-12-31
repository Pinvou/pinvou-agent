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
HEADER_READ_DEADLINE_SECONDS = 15
IDLE_KEEPALIVE_TIMEOUT_SECONDS = 120
# Header-block caps enforced while parsing, pre-auth: the 15s header deadline
# bounds read time, not the memory already retained for lines read into the
# email parser (a flood of header lines within the window accumulates it all
# before the deadline closes the connection). The request line itself stays
# stdlib-capped (a 414 above 64 KiB).
MAX_HEADER_BYTES = 64 * 1024
MAX_HEADER_LINES = 100
# socketserver's default backlog of 5 drops SYNs on connection bursts before
# the overload path can deliver its instant 503.
REQUEST_QUEUE_SIZE = 64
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
                drain_socket_bounded(request, budget=0.02)
                self.shutdown_request(request)
                return
            try:
                threading.Thread(target=self._close_overloaded_request,
                                 args=(request,), daemon=True).start()
            except Exception:
                self._overload_drainers.release()
                try:
                    request.sendall(OVERLOAD_RESPONSE)
                except OSError:
                    pass
                drain_socket_bounded(request, budget=0.02)
                self.shutdown_request(request)
            except BaseException:
                self._overload_drainers.release()
                raise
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

    def handle_error(self, request, client_address):
        # Never dump raw tracebacks to stderr: upstream/header-building errors
        # can embed secret header values, and routine client disconnects are
        # expected during cancelled trials.
        pass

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


class _HeaderLimitExceeded(Exception):
    """Raised while parsing request headers past MAX_HEADER_BYTES/LINES.

    Handler.handle_one_request converts this into a fast 431 before auth,
    forwarding, or the wall-clock header deadline can spend more memory."""


class _HeaderDeadlineStream:
    """File-like wrapper enforcing a wall-clock deadline across header reads.

    Every refill performs at most one underlying read1() call and re-checks the
    monotonic deadline on each chunk, so a client dribbling bytes faster than
    the per-recv socket timeout cannot hold a handler slot past the header
    budget. Bytes read past a line end are buffered for subsequent reads so a
    request body arriving with the headers is never lost.
    """

    def __init__(self, connection, raw):
        self._connection = connection
        self._raw = raw
        self._buffer = bytearray()
        self._deadline = None
        self._header_lines = 0
        self._header_bytes = 0

    def has_buffered_data(self):
        return bool(self._buffer)

    def begin_headers(self, budget_seconds):
        self._deadline = time.monotonic() + budget_seconds
        self._header_lines = 0
        self._header_bytes = 0

    def end_headers(self):
        self._deadline = None
        try:
            self._connection.settimeout(IDLE_KEEPALIVE_TIMEOUT_SECONDS)
        except OSError:
            pass

    def _apply_read_timeout(self):
        if self._deadline is not None:
            remaining = self._deadline - time.monotonic()
            if remaining <= 0:
                raise socket.timeout("request header read deadline exceeded")
            self._connection.settimeout(min(remaining, IDLE_KEEPALIVE_TIMEOUT_SECONDS))
        else:
            self._connection.settimeout(IDLE_KEEPALIVE_TIMEOUT_SECONDS)

    def _read_raw_chunk(self, size):
        """At most one underlying call, possibly fewer bytes than asked.

        The buffered raw stream exposes read1; the unbuffered SocketIO does
        not, and its read(n) is exactly one recv — the same contract."""
        read1 = getattr(self._raw, "read1", None)
        if read1 is not None:
            return read1(size)
        return self._raw.read(65536 if size is None or size < 0 else size)

    def readline(self, size=-1):
        size = -1 if size is None else size
        while True:
            search_end = len(self._buffer) if size < 0 else min(size, len(self._buffer))
            newline = self._buffer.find(b"\n", 0, search_end)
            if newline != -1:
                end = newline + 1
                break
            if 0 <= size <= len(self._buffer):
                end = size
                break
            self._apply_read_timeout()
            chunk = self._read_raw_chunk(65536)
            if not chunk:
                end = len(self._buffer)
                break
            self._buffer.extend(chunk)
        data = bytes(self._buffer[:end])
        del self._buffer[:end]
        if self._deadline is not None:
            self._account_header_line(data)
        return data

    def _account_header_line(self, data):
        """Count header-block lines/bytes and fail fast past the caps.

        The monotonic deadline bounds read time, not the memory the parser
        retains for lines already read, so every header-phase line is
        accounted here. The first line is the request line: the stdlib
        already caps its length (414 above 64 KiB) and that mapping must
        stay a 414, not a header-cap 431. The terminating blank line ends
        parsing and is not a flood line; its two bytes stay uncounted."""
        if data in (b"\r\n", b"\n", b""):
            return
        if not self._header_lines:
            self._header_lines = 1
            return
        self._header_lines += 1
        self._header_bytes += len(data)
        if self._header_lines > MAX_HEADER_LINES:
            raise _HeaderLimitExceeded("request header line count exceeded")
        if self._header_bytes > MAX_HEADER_BYTES:
            raise _HeaderLimitExceeded("request header size exceeded")

    def read1(self, size=-1):
        if self._buffer:
            end = len(self._buffer) if size is None or size < 0 else min(size, len(self._buffer))
            data = bytes(self._buffer[:end])
            del self._buffer[:end]
            return data
        return self._read_raw_chunk(size)

    def read(self, size=-1):
        if size is None or size < 0:
            data = self.read1()
            rest = self._raw.read()
            return data + (rest or b"")
        chunks = []
        remaining = size
        while remaining > 0:
            chunk = self.read1(remaining)
            if not chunk:
                break
            chunks.append(chunk)
            remaining -= len(chunk)
        return b"".join(chunks)

    def __getattr__(self, name):
        return getattr(self._raw, name)


class UnixHTTPServer(BoundedThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True
    request_queue_size = REQUEST_QUEUE_SIZE


class LocalHTTPServer(BoundedThreadingMixIn, ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = REQUEST_QUEUE_SIZE


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_UPSTREAM_CONNECTION_TRACKER = threading.local()


def _tracked_connection(kind):
    """Return a connection constructor registering every connection it builds
    with the serving handler thread's tracker, so forward()'s cancel watcher
    can shut down in-flight upstream sockets on a client disconnect."""
    def create(*args, **kwargs):
        connection = kind(*args, **kwargs)
        connections = getattr(_UPSTREAM_CONNECTION_TRACKER, "connections", None)
        if connections is not None:
            connections.append(connection)
        return connection
    return create


_TRACKED_HTTP_CONNECTION = _tracked_connection(http.client.HTTPConnection)
_TRACKED_HTTPS_CONNECTION = _tracked_connection(http.client.HTTPSConnection)


class ForwardHTTP(HTTPHandler):
    def http_open(self, req):
        return self.do_open(_TRACKED_HTTP_CONNECTION, req)


class ForwardHTTPS(HTTPSHandler):
    def https_open(self, req):
        return self.do_open(_TRACKED_HTTPS_CONNECTION, req, context=self._context)


_UPSTREAM_OPENER_LOCK = threading.Lock()
_UPSTREAM_OPENER = None
_UPSTREAM_OPENER_BUILDER = None


def _upstream_opener():
    """Build the upstream opener once and reuse it across requests/threads.

    Opener construction dominates the per-request cost of forwarding (~11 ms
    measured: handler scan, proxy-environment lookup, HTTPS context), and the
    handlers are stateless across calls — redirect refusal is constant,
    per-call state lives on the Request/response pair, and in-flight
    connection tracking rides the thread-local above. The builder is resolved
    through the module global on every call and the cached opener is dropped
    when that callable's identity changes, keeping build_opener patchable
    from tests."""
    global _UPSTREAM_OPENER, _UPSTREAM_OPENER_BUILDER
    builder = build_opener
    with _UPSTREAM_OPENER_LOCK:
        if _UPSTREAM_OPENER is None or _UPSTREAM_OPENER_BUILDER is not builder:
            _UPSTREAM_OPENER = builder(NoRedirect(), ForwardHTTP(), ForwardHTTPS())
            _UPSTREAM_OPENER_BUILDER = builder
        return _UPSTREAM_OPENER


def validate_upstream_key(key):
    """Return a stripped, HTTP-header-safe upstream API key or fail with a
    static (credential-free) configuration error before serving."""
    if not isinstance(key, str):
        raise ValueError("configured model credential must be a string")
    stripped = key.strip(" \t\r\n")
    if not stripped or any(ord(ch) < 0x20 or 0x7f <= ord(ch) <= 0x9f for ch in stripped):
        raise ValueError("configured model credential is empty or contains invalid characters")
    try:
        stripped.encode("latin-1")
    except UnicodeEncodeError:
        raise ValueError("configured model credential is not latin-1 encodable") from None
    return stripped


def resolve_key(cli, home_template, model_id):
    env = dict(os.environ, PINVOU3_HOME=str(home_template))
    result = subprocess.run([str(cli), "--output", "json", "models", "show", model_id, "--reveal-key"],
                            env=env, capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError("configured model credential resolution failed")
    result = json.loads(result.stdout)
    if not isinstance(result, dict):
        raise RuntimeError("configured model credential resolution returned no JSON object")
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
        self._key = validate_upstream_key(resolve_key(cli, home_template, model_id))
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
            timeout = IDLE_KEEPALIVE_TIMEOUT_SECONDS
            body_chunk_timeout = HANDLER_TIMEOUT_SECONDS

            def setup(self):
                super().setup()
                self._served_requests = 0
                self._fresh_connection_started = time.monotonic()
                # The wrapper's raw stream must be unbuffered (SocketIO):
                # a buffered raw read1 retains surplus body-tail bytes inside
                # the BufferedReader where has_buffered_data (wrapper
                # bytearray only) and the select gate cannot see them, so a
                # pipelined next request glued after a short body tail would
                # idle past the 120s close and be DROPPED although fully
                # buffered (vanilla http.server serves it). The wrapper keeps
                # its own bytearray buffering semantics; read1 still performs
                # at most one underlying recv.
                buffered_raw = self.rfile
                self.rfile = self.connection.makefile("rb", buffering=0)
                buffered_raw.close()
                self._header_stream = _HeaderDeadlineStream(self.connection, self.rfile)
                self.rfile = self._header_stream

            def handle_expect_100(self):
                # The stdlib interim "100 Continue" write happens between
                # header parsing and forward()'s own end_headers(): end the
                # header-read deadline first so the interim write cannot
                # inherit the leftover 15s read timeout (same defect class
                # the GET/CL:0 response path already closed).
                self._header_stream.end_headers()
                return super().handle_expect_100()

            def handle_one_request(self):
                # Established keep-alive idle waits use IDLE_KEEPALIVE_TIMEOUT_SECONDS;
                # a brand-new connection that never sends byte one still gets only
                # HEADER_READ_DEADLINE_SECONDS. The fresh-connection wait and the
                # header-read budget share one wall-clock deadline so a first byte
                # arriving near the select deadline cannot earn a second full budget.
                if not self._header_stream.has_buffered_data():
                    if self._served_requests:
                        idle_budget = IDLE_KEEPALIVE_TIMEOUT_SECONDS
                        header_budget = HEADER_READ_DEADLINE_SECONDS
                    else:
                        remaining = (HEADER_READ_DEADLINE_SECONDS
                                     - (time.monotonic() - self._fresh_connection_started))
                        if remaining <= 0:
                            self.close_connection = True
                            return
                        idle_budget = remaining
                        header_budget = remaining
                    try:
                        self.connection.settimeout(idle_budget)
                        ready, _, _ = select.select([self.connection], [], [], idle_budget)
                    except OSError:
                        self.close_connection = True
                        return
                    if not ready:
                        self.close_connection = True
                        return
                    if not self._served_requests:
                        header_budget = (HEADER_READ_DEADLINE_SECONDS
                                         - (time.monotonic() - self._fresh_connection_started))
                        if header_budget <= 0:
                            self.close_connection = True
                            return
                else:
                    header_budget = HEADER_READ_DEADLINE_SECONDS
                self._header_stream.begin_headers(header_budget)
                try:
                    super().handle_one_request()
                    self._served_requests += 1
                except _HeaderLimitExceeded:
                    # Parsing-stage flood rejection, pre-auth: stdlib
                    # parse_request only maps http.client exceptions, so the
                    # wrapper's own caps are converted here. reject() drains
                    # the unread flood bytes before the close.
                    self.reject(431)
                finally:
                    self._header_stream.end_headers()
                    try:
                        self.connection.settimeout(IDLE_KEEPALIVE_TIMEOUT_SECONDS)
                    except OSError:
                        pass

            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.forward()

            def do_POST(self):
                self.forward()

            def send_error(self, code, message=None, explain=None):
                stream = getattr(self, "_header_stream", None)
                if stream is not None:
                    # Error responses are written after header parsing ends;
                    # do not inherit the leftover header-read deadline.
                    stream.end_headers()
                try:
                    super().send_error(code, message, explain)
                finally:
                    if self.close_connection:
                        self._drain_reject_body(0.1 if code == 408 else 0.3)

            def _drain_reject_body(self, budget):
                if getattr(self, "_reject_drained", False):
                    return
                self._reject_drained = True
                try:
                    self.wfile.flush()
                except OSError:
                    pass
                # Runs on a handler thread (never the accept loop): drain unread
                # request bytes so clients receive the HTTP status before FIN.
                drain_socket_bounded(self.connection, budget=budget)

            def reject(self, code, message=None):
                self.close_connection = True
                try:
                    self.send_error(code, message)
                except OSError:
                    # The rejection write itself can hit an already-RST
                    # client (BrokenPipeError through send_response/wfile):
                    # restore the base driver's swallow so it cannot escape
                    # through the generic handle_error path. The end state
                    # is identical either way; only the handler-thread crash
                    # differs. The drain logic keeps its own guards.
                    pass

            def content_length(self):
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
                # Header parsing is complete; restore the idle/response write
                # timeout before any GET (or Content-Length: 0 POST) response
                # streaming inherits the leftover header-read deadline.
                self._header_stream.end_headers()
                # compare_digest 的 str 形态要求两侧均为纯 ASCII：http.client
                # 允许 latin-1 可编码的头部值，非 ASCII 直接 TypeError 会让
                # 处理线程裸崩、连接硬断而非干净 403（round-h 评审 P3）。
                auth = self.headers.get("Authorization", "")
                if not hmac.compare_digest(auth.encode("utf-8", "surrogatepass"),
                                           ("Bearer " + owner._capability).encode()):
                    self.reject(403)
                    return
                try:
                    path = urlsplit(self.path).path
                except ValueError:
                    self.reject(400)
                    return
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
                    handler_timeout = self.body_chunk_timeout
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
                            self.connection.settimeout(IDLE_KEEPALIVE_TIMEOUT_SECONDS)
                        except OSError:
                            pass
                elif self.headers.get_all("Content-Length") is not None:
                    # GET bodies are not part of the forwarded contract. Reject
                    # non-empty bodies and close so unread bytes are never
                    # parsed as the next request on a pooled connection.
                    length, status = self.content_length()
                    if length is None or length != 0:
                        self.reject(status if length is None else 400)
                        return
                if body and len(body) <= MAX_WIRE_SHAPES_BYTES:
                    try:
                        payload = json.loads(body)
                    except (ValueError, RecursionError):
                        payload = None
                    # 合法 JSON 但非对象（[...]/42/null）按不可解析体处理：
                    # 只跳过 wire shape 记录、照常转发。payload.get 在非字典
                    # 上抛 AttributeError 会裸崩处理线程——round-c 给 extra_api
                    # 加过同类非字典守卫，代理的记录点是同一类的遗漏（round-h 评审 P3）。
                    if isinstance(payload, dict):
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
                # Publish this request's in-flight connections for the shared
                # opener's tracked constructors (see _tracked_connection).
                _UPSTREAM_CONNECTION_TRACKER.connections = connections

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
                        response = _upstream_opener().open(request, timeout=240)
                    except HTTPError as error:
                        response = error
                    except (OSError, URLError, http.client.HTTPException, ValueError):
                        # Upstream failed (or header ValueError) before any response
                        # bytes: client is still connected, so send a sanitized 502.
                        self.reject(502, "configured model transport unavailable")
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
                                self.reject(502, "configured model transport unavailable")
                                return
                            if not chunk:
                                break
                            self.wfile.write(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
                            self.wfile.flush()
                        self.wfile.write(b"0\r\n\r\n")
                        self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError):
                    self.close_connection = True
                    return  # 客户端写侧断开：无处可回 502
                except (OSError, URLError, http.client.HTTPException, ValueError):
                    self.reject(502, "configured model transport unavailable")
                finally:
                    finished.set()
                    _UPSTREAM_CONNECTION_TRACKER.connections = None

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
