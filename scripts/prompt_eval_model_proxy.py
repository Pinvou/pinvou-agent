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
import secrets
import select
import socket
import socketserver
import subprocess
import threading
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPHandler, HTTPRedirectHandler, HTTPSHandler, Request, build_opener


MAX_PROXY_BODY_BYTES = 32 * 1024 * 1024
MAX_WIRE_SHAPES = 256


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
        return {k: ("" if k in {"api_key", "password", "access_token", "refresh_token", "secret"} or k.endswith("_api_key")
                    else scrub(v)) for k, v in value.items()
                if k not in {"credential_ref", "credential_state", "credential_action", "has_secret"}}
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

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.forward()

            def do_POST(self):
                self.forward()

            def forward(self):
                # compare_digest 的 str 形态要求两侧均为纯 ASCII：http.client
                # 允许 latin-1 可编码的头部值，非 ASCII 直接 TypeError 会让
                # 处理线程裸崩、连接硬断而非干净 403（round-h 评审 P3）。
                auth = self.headers.get("Authorization", "")
                if not hmac.compare_digest(auth.encode("utf-8", "surrogatepass"),
                                           ("Bearer " + owner._capability).encode()):
                    self.send_error(403)
                    return
                path = urlsplit(self.path).path
                if path not in {"/v1/chat/completions", "/v1/models", "/v1/responses"}:
                    self.send_error(404)
                    return
                body = None
                if self.command == "POST":
                    raw_length = self.headers.get("Content-Length", "0")
                    try:
                        length = int(raw_length)
                    except (TypeError, ValueError):
                        self.send_error(400)
                        self.close_connection = True
                        return
                    if length < 0:
                        self.send_error(400)
                        self.close_connection = True
                        return
                    if length > MAX_PROXY_BODY_BYTES:
                        self.send_error(413)
                        self.close_connection = True
                        return
                    body = self.rfile.read(length)
                if body:
                    try:
                        payload = json.loads(body)
                    except ValueError:
                        payload = None
                    # 合法 JSON 但非对象（[...]/42/null）按不可解析体处理：
                    # 只跳过 wire shape 记录、照常转发。payload.get 在非字典
                    # 上抛 AttributeError 会裸崩处理线程——round-c 给 extra_api
                    # 加过同类非字典守卫，代理的记录点是同一类的遗漏（round-h 评审 P3）。
                    if isinstance(payload, dict):
                        public_parameters = {"model", "stream", "temperature", "top_p", "top_k", "max_tokens",
                                             "max_completion_tokens", "reasoning_effort", "thinking", "enable_thinking",
                                             "chat_template_kwargs", "presence_penalty", "frequency_penalty", "seed",
                                             "tool_choice", "parallel_tool_calls"}
                        if len(owner.wire_shapes) < MAX_WIRE_SHAPES:
                            owner.wire_shapes.append({"path": path, "model": payload.get("model"),
                                                      "parameters": {k: v for k, v in payload.items() if k in public_parameters}})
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

            class UnixHTTPServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
                daemon_threads = True

            self.server = UnixHTTPServer(str(socket_path), Handler)
            socket_path.chmod(0o600)
            local_endpoint = "http://127.0.0.1:18000/v1"
        else:
            self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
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

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        if self.socket_path is not None:
            self.socket_path.unlink(missing_ok=True)
