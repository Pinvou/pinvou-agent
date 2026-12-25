import errno
import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


PACKAGE = Path(__file__).resolve().parent
SERVER_PATH = PACKAGE / "server.py"
MODULE_NAME = "pinvou_gongwen_server_test"
ENOTSUP = getattr(errno, "ENOTSUP", getattr(errno, "EOPNOTSUPP", 45))


def _load_server_module():
    spec = importlib.util.spec_from_file_location(MODULE_NAME, SERVER_PATH)
    module = importlib.util.module_from_spec(spec)
    sys.modules[MODULE_NAME] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(MODULE_NAME, None)
        raise
    return module


try:
    server = _load_server_module()
except ImportError as exc:
    # Dep-less host: under pytest collection ("pytest" is already in
    # sys.modules) use the module-level skip so pytest reports a clean skip;
    # under the plain native runner print the [SKIP] line and exit 0 — a
    # missing optional dependency must never become a failure exit or a
    # traceback.
    if "pytest" in sys.modules:
        import pytest
        pytest.skip("gongwen server dependencies unavailable: %s" % exc,
                    allow_module_level=True)
    print("[SKIP] gongwen server dependencies unavailable: %s" % exc)
    sys.exit(0)

gbt9704_styles = server.gbt9704_styles

REQUEST = {
    "jsonrpc": "2.0",
    "id": 2,
    "method": "tools/call",
    "params": {
        "name": "make_gongwen",
        "arguments": {
            "filename": "session-fixture",
            "文种": "通知",
            "标题": "关于测试的通知",
            "主送机关": "测试组：",
            "正文": "请核实会话归属。",
            "成文日期": "2026年11月26日",
            "发文机关": "测试办公室",
        },
    },
}
INIT_MESSAGES = [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
    {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}},
]


def _docx_text(path):
    with zipfile.ZipFile(path) as document:
        return document.read("word/document.xml").decode("utf-8")


def _mcp_subprocess(args, requests, env=None, timeout=60):
    stdin = "".join(json.dumps(m, ensure_ascii=False) + "\n" for m in requests)
    proc = subprocess.run(
        [sys.executable, "-B", str(SERVER_PATH), *args],
        input=stdin.encode("utf-8"),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    messages = {}
    for line in proc.stdout.decode("utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        if isinstance(msg, dict) and "id" in msg:
            messages[msg["id"]] = msg
    return proc, messages


def generate(artifacts, fallback, filename=REQUEST["params"]["arguments"]["filename"]):
    request = {
        **REQUEST,
        "params": {
            **REQUEST["params"],
            "arguments": {**REQUEST["params"]["arguments"], "filename": filename},
        },
    }
    proc, messages = _mcp_subprocess(
        [f"--session-artifacts-dir={artifacts}"],
        [*INIT_MESSAGES, request],
        env={**os.environ, "PINVOU3_SESSION_ARTIFACTS": str(fallback)},
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"server exited {proc.returncode}: {proc.stderr.decode('utf-8', errors='replace')}"
        )
    init = messages[1].get("result", {})
    assert init.get("serverInfo", {}).get("name") == "pinvou3-gongwen", init
    call_result = messages[2].get("result") or {}
    content = call_result.get("content") or []
    if not content:
        raise AssertionError(f"tools/call returned no content: {messages[2]}")
    return json.loads(content[0]["text"])


def _directory_redirect(path, target):
    if os.name == "nt":
        # A directory junction exercises the reparse-point check without
        # requiring the Windows symbolic-link privilege on the test runner.
        import _winapi

        _winapi.CreateJunction(target, path)
    else:
        os.symlink(target, path, target_is_directory=True)


class _IsolatedTestCase(unittest.TestCase):
    def setUp(self):
        super().setUp()
        self._had_env = "PINVOU3_SESSION_ARTIFACTS" in os.environ
        self._old_env = os.environ.get("PINVOU3_SESSION_ARTIFACTS")
        self._old_session_dir = server._session_artifacts_dir
        self._env_dir_ctx = tempfile.TemporaryDirectory(prefix="gongwen_test_env_")
        os.environ["PINVOU3_SESSION_ARTIFACTS"] = self._env_dir_ctx.name
        server._session_artifacts_dir = None

    def tearDown(self):
        server._session_artifacts_dir = self._old_session_dir
        if self._had_env:
            os.environ["PINVOU3_SESSION_ARTIFACTS"] = self._old_env
        else:
            os.environ.pop("PINVOU3_SESSION_ARTIFACTS", None)
        self._env_dir_ctx.cleanup()
        super().tearDown()


class GongwenSessionArtifactsTest(_IsolatedTestCase):
    def test_managed_connector_publishes_only_in_its_own_session(self):
        with tempfile.TemporaryDirectory() as root:
            sessions = Path(root) / "sessions"
            first = sessions / "controlled-a" / "artifacts"
            second = sessions / "controlled-b" / "artifacts"
            fallback = sessions / "default" / "artifacts"

            for destination in (first, second):
                result = generate(destination, fallback)
                self.assertTrue(result["ok"], result)
                published = destination / "session-fixture.docx"
                self.assertEqual(Path(result["path"]), published)
                self.assertEqual(list(destination.iterdir()), [published])
                self.assertIn("请核实会话归属。", _docx_text(published))

            self.assertFalse(fallback.exists())

    def test_hidden_and_office_lock_names_are_discoverable(self):
        with tempfile.TemporaryDirectory() as root:
            artifacts = Path(root) / "controlled" / "artifacts"
            fallback = Path(root) / "default"
            for filename in [".draft", "~$draft"]:
                result = generate(artifacts, fallback, filename)
                self.assertTrue(result["ok"], result)
                published = artifacts / f"公文-{filename}.docx"
                self.assertEqual(Path(result["path"]), published)
                self.assertTrue(published.is_file())
            self.assertFalse(fallback.exists())

    def test_unavailable_session_directory_never_falls_back(self):
        with tempfile.TemporaryDirectory() as root:
            blocked = Path(root) / "unavailable"
            blocked.write_text("blocked directory", encoding="utf-8")
            fallback = Path(root) / "default"
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")
            with patch.object(server, "_session_artifacts_dir", str(blocked / "artifacts")):
                result = server.make_gongwen(filename="session-fixture", **fields)
            self.assertFalse(result["ok"], result)
            self.assertNotIn("path", result)
            self.assertIn("无法创建", result["error"], result)
            self.assertNotIn(str(blocked), result["error"], "错误信息不得泄露配置路径")
            self.assertEqual(list(Path(root).iterdir()), [blocked])
            self.assertFalse(fallback.exists())

    def test_env_session_artifacts_path_uses_staging_and_publish(self):
        # Flag absent (_session_artifacts_dir is None): today's production
        # PINVOU3_SESSION_ARTIFACTS path stages hidden temp renders and claims a
        # fresh visible name without leaving stage dirs behind.
        with tempfile.TemporaryDirectory() as root:
            env_dir = os.path.join(root, "sessions", "default", "artifacts")
            os.makedirs(env_dir)
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")
            with patch.dict(os.environ, {"PINVOU3_SESSION_ARTIFACTS": env_dir}):
                first = server.make_gongwen(filename="result", **fields)
                second = server.make_gongwen(filename="result", **fields)
            self.assertTrue(first["ok"] and second["ok"], (first, second))
            self.assertEqual(os.path.dirname(first["path"]), env_dir)
            self.assertNotEqual(first["path"], second["path"])
            self.assertEqual(sorted(os.listdir(env_dir)), ["result (2).docx", "result.docx"])
            self.assertTrue(all(os.path.isfile(p) for p in (first["path"], second["path"])))

    def test_env_session_artifacts_partial_render_leaves_nothing_visible(self):
        with tempfile.TemporaryDirectory() as root:
            env_dir = os.path.join(root, "artifacts")
            os.makedirs(env_dir)
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")

            def render_then_fail(_fields, path):
                with open(path, "wb") as handle:
                    handle.write(b"partial")
                raise OSError("injected write failure")

            with patch.dict(os.environ, {"PINVOU3_SESSION_ARTIFACTS": env_dir}):
                with patch.object(gbt9704_styles, "render_gongwen", side_effect=render_then_fail):
                    failed = server.make_gongwen(filename="result", **fields)
            self.assertFalse(failed["ok"], failed)
            self.assertEqual(os.listdir(env_dir), [])


class GongwenStagingGuardTest(_IsolatedTestCase):
    def test_redirected_session_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "other-session")
            session = os.path.join(root, "sessions", "controlled")
            os.mkdir(target)
            os.makedirs(os.path.dirname(session))
            _directory_redirect(session, target)
            destination = os.path.join(session, "artifacts")
            with patch.object(server, "_session_artifacts_dir", destination):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertFalse(result["ok"], result)
            self.assertIn("产物目录", result["error"], result)
            # Redirect rejections must carry the redirect-specific message
            # (no longer collapsed into the generic creation failure).
            self.assertIn("重定向", result["error"], result)
            self.assertNotIn(destination, result["error"], "错误信息不得泄露配置路径")
            self.assertEqual(os.listdir(target), [], "不得在重定向目标下创建产物目录")

    def test_redirected_artifact_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "other-artifacts")
            artifacts = os.path.join(root, "sessions", "controlled", "artifacts")
            os.mkdir(target)
            os.makedirs(os.path.dirname(artifacts))
            _directory_redirect(artifacts, target)
            with patch.object(server, "_session_artifacts_dir", artifacts):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertFalse(result["ok"], result)
            self.assertIn("产物目录", result["error"], result)
            self.assertIn("重定向", result["error"], result)
            self.assertNotIn(artifacts, result["error"], "错误信息不得泄露配置路径")
            self.assertEqual(os.listdir(target), [], "不得写入重定向的产物目录")

    def test_relative_artifacts_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as root:
            cwd = os.getcwd()
            os.chdir(root)
            try:
                with patch.object(
                    server, "_session_artifacts_dir", os.path.join("rel", "sess", "artifacts")
                ):
                    result = server.make_gongwen(**REQUEST["params"]["arguments"])
            finally:
                os.chdir(cwd)
            self.assertFalse(result["ok"], result)
            self.assertIn("产物目录", result["error"], result)
            # Relative-path rejection must carry the invalid-path message.
            self.assertIn("无效", result["error"], result)
            self.assertNotIn("rel", result["error"], "错误信息不得泄露配置路径")
            self.assertEqual(os.listdir(root), [], "相对路径配置不得在进程当前目录建目录或落盘")

    def test_stage_cleanup_failure_after_publish_still_reports_success(self):
        with tempfile.TemporaryDirectory() as root:
            destination = os.path.join(root, "sessions", "controlled", "artifacts")
            real_tempdir = tempfile.TemporaryDirectory

            class FlakyCleanup(real_tempdir):
                def __exit__(self, *args):
                    raise OSError("fixture cleanup failure")

            with patch.object(
                server, "tempfile", SimpleNamespace(TemporaryDirectory=FlakyCleanup)
            ):
                with patch.object(server, "_session_artifacts_dir", destination):
                    result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertTrue(result["ok"], result)
            self.assertTrue(os.path.isfile(result["path"]), result)

    def test_partial_render_stage_is_cleaned_and_recovery_publishes(self):
        with tempfile.TemporaryDirectory() as root:
            destination = os.path.join(root, "sessions", "controlled", "artifacts")
            os.makedirs(destination)
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")

            seen_paths = []

            def render_then_fail(_fields, path):
                seen_paths.append(path)
                with open(path, "wb") as handle:
                    handle.write(b"incomplete docx")
                raise OSError("fixture write failure after partial output")

            with patch.object(server, "_session_artifacts_dir", destination):
                with patch.object(
                    gbt9704_styles, "render_gongwen", side_effect=render_then_fail
                ):
                    failed = server.make_gongwen(filename="result", **fields)
                self.assertFalse(failed["ok"], failed)
                self.assertEqual(os.listdir(destination), [], "半成品文档或残留 stage 目录不得留在产物目录")
                recovered = server.make_gongwen(filename="result", **fields)
            self.assertTrue(seen_paths, "render side effect must have run")
            stage_rel = os.path.relpath(os.path.dirname(seen_paths[0]), destination)
            self.assertTrue(
                stage_rel.startswith(".gongwen-") and os.sep not in stage_rel,
                f"render must run inside the hidden stage directory: {stage_rel}",
            )
            self.assertTrue(recovered["ok"], recovered)
            self.assertEqual(os.listdir(destination), ["result.docx"])

    def test_relocated_sessions_root_is_supported(self):
        # Positive control: the trust anchor is the session directory itself, so
        # relocating a symlinked ancestor above it stays allowed.
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "relocated-sessions")
            sessions = os.path.join(root, "sessions")
            os.mkdir(target)
            _directory_redirect(sessions, target)
            destination = os.path.join(sessions, "controlled", "artifacts")
            with patch.object(server, "_session_artifacts_dir", destination):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertTrue(result["ok"], result)
            self.assertEqual(Path(result["path"]), Path(destination) / "session-fixture.docx", result)
            published = Path(target) / "controlled" / "artifacts" / "session-fixture.docx"
            self.assertTrue(published.is_file())

    def test_stale_stage_dir_sweep(self):
        with tempfile.TemporaryDirectory() as root:
            stale = os.path.join(root, ".gongwen-stale")
            fresh = os.path.join(root, ".gongwen-fresh")
            other_old = os.path.join(root, "other-old")
            keep = os.path.join(root, ".gongwen-file")
            for directory in (stale, fresh, other_old):
                os.mkdir(directory)
            old = time.time() - 2 * 3600
            for path in (stale, other_old):
                os.utime(path, (old, old))
            with open(keep, "wb") as handle:
                handle.write(b"document")
            os.utime(keep, (old, old))
            server._sweep_stale_stage_dirs(root, now=time.time())
            self.assertFalse(os.path.exists(stale), "超龄 stage 目录应被回收")
            self.assertTrue(os.path.isdir(fresh), "新鲜 stage 目录不得被误删")
            self.assertTrue(os.path.isdir(other_old), "非 stage 前缀的超龄目录不得被删除")
            self.assertTrue(os.path.isfile(keep), "同名前缀的普通文件不得被当目录清理")

    def test_trailing_separator_artifact_directory_is_rejected(self):
        # normpath before lstat prevents trailing "/", "/.", "//" from making
        # lstat follow a symlinked final component or dirname strip the parent.
        for suffix in ("/", "/.", "/./", "//"):
            with tempfile.TemporaryDirectory() as root:
                target = os.path.join(root, "outside")
                artifacts = os.path.join(root, "sessions", "controlled", "artifacts")
                os.mkdir(target)
                os.makedirs(os.path.dirname(artifacts))
                _directory_redirect(artifacts, target)
                with patch.object(server, "_session_artifacts_dir", artifacts + suffix):
                    result = server.make_gongwen(**REQUEST["params"]["arguments"])
                self.assertFalse(result["ok"], (suffix, result))
                self.assertIn("产物目录", result["error"], (suffix, result))
                self.assertIn("重定向", result["error"], (suffix, result))
                self.assertEqual(os.listdir(target), [], "尾随分隔符不得绕过重定向守卫: %r" % suffix)

    def test_trailing_separator_session_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "other-session")
            session = os.path.join(root, "sessions", "controlled")
            os.mkdir(target)
            os.makedirs(os.path.dirname(session))
            _directory_redirect(session, target)
            destination = os.path.join(session, "artifacts") + "/"
            with patch.object(server, "_session_artifacts_dir", destination):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertFalse(result["ok"], result)
            self.assertIn("产物目录", result["error"], result)
            self.assertIn("重定向", result["error"], result)
            self.assertEqual(os.listdir(target), [], "尾随分隔符不得绕过会话目录守卫")

    def test_filesystem_root_artifacts_dir_is_invalid_in_process(self):
        # 发布守卫钉:文件系统根("/",posix 上词法归一后仍保留的 "//")必须被
        # 判 _SessionArtifactsInvalidError —— 守卫在 makedirs 之前词法拒绝
        # (session == directory)。删除该守卫的变异下,原 40/40 全绿(缺口),
        # 本测试变红。
        for root in ("/", "//"):
            with self.subTest(root=root):
                with self.assertRaises(server._SessionArtifactsInvalidError) as ctx:
                    server._prepare_session_artifacts_dir(root)
                self.assertIn("Invalid session output directory", str(ctx.exception))

    def test_publish_claim_takes_next_free_name(self):
        with tempfile.TemporaryDirectory() as root:
            existing = os.path.join(root, "result.docx")
            with open(existing, "wb") as handle:
                handle.write(b"previous artifact")
            pending = os.path.join(root, ".gongwen-stage-pending")
            with open(pending, "wb") as handle:
                handle.write(b"new artifact")
            out = server._publish_claim(pending, root, "result")
            self.assertEqual(os.path.basename(out), "result (2).docx", out)
            with open(existing, "rb") as handle:
                self.assertEqual(handle.read(), b"previous artifact", "已发布产物不得被覆盖")

    def test_publish_claim_suffix_stepping_is_bounded(self):
        # 对抗性占用上限钉。两个变异面:
        #   - 删除 _PUBLISH_CLAIM_MAX_SUFFIX_STEPS 常量 → patch.object(下方)抛
        #     AttributeError 立即红;
        #   - 只删循环内的到顶检查 → 本测试按构造挂死(os.link 永远 EEXIST、循环
        #     无界),挂死无法在套件内变红 —— 常量存在性断言是变异可见性的兜底,
        #     运行时防护靠 native runner 的 timeout 判红。
        self.assertTrue(hasattr(server, "_PUBLISH_CLAIM_MAX_SUFFIX_STEPS"),
                        "bounded-step 常量被删除:无界步进变异会让下面的测试挂死而非变红")
        calls = []

        def counting_link(src, dst, *args, **kwargs):
            calls.append(dst)
            raise FileExistsError(errno.EEXIST, "occupied")

        with patch.object(server, "_PUBLISH_CLAIM_MAX_SUFFIX_STEPS", 50):
            with patch.object(os, "link", side_effect=counting_link):
                with patch.object(os.path, "lexists", return_value=True):
                    # 上限边界:恰好尝试 50 个候选(n=1..50)后到顶抛错,不空转。
                    with self.assertRaises(OSError) as ctx:
                        server._publish_claim("pending", "unused-dir", "result")
                    self.assertIn(
                        "no free artifact name after 50 candidates", str(ctx.exception)
                    )
        self.assertEqual(len(calls), 50, calls)
        # make_gongwen 已把该 OSError 转成错误 dict(优雅失败,不炸 handler、
        # 不留可见产物)。
        fields = dict(REQUEST["params"]["arguments"])
        fields.pop("filename")
        with patch.object(server, "_PUBLISH_CLAIM_MAX_SUFFIX_STEPS", 50):
            with patch.object(os, "link", side_effect=counting_link):
                with patch.object(os.path, "lexists", return_value=True):
                    with tempfile.TemporaryDirectory() as art:
                        with patch.object(server, "_session_artifacts_dir", art):
                            result = server.make_gongwen(filename="capped", **fields)
                        self.assertFalse(result["ok"], result)
                        self.assertIn("no free artifact name", result["error"], result)
                        self.assertEqual(os.listdir(art), [], os.listdir(art))

    def test_sweep_does_not_follow_symlinked_artifacts_root(self):
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "outside")
            os.mkdir(target)
            stale = os.path.join(target, ".gongwen-stale")
            os.mkdir(stale)
            old = time.time() - 2 * 3600
            os.utime(stale, (old, old))
            link = os.path.join(root, "artifacts")
            _directory_redirect(link, target)
            server._sweep_stale_stage_dirs(link, now=time.time())
            self.assertTrue(os.path.isdir(stale), "符号链接产物根不得被穿透清扫")
            self.assertTrue(os.path.isdir(link), "符号链接本体不得被改动")

    def test_sweep_skips_relative_artifacts_root(self):
        with tempfile.TemporaryDirectory() as root:
            os.makedirs(os.path.join(root, "nested"))
            stale = os.path.join(root, "nested", "rel-artifacts", ".gongwen-stale")
            os.makedirs(stale)
            old = time.time() - 2 * 3600
            os.utime(stale, (old, old))
            cwd = os.getcwd()
            os.chdir(root)
            try:
                server._sweep_stale_stage_dirs(os.path.join("nested", "rel-artifacts"), now=time.time())
            finally:
                os.chdir(cwd)
            self.assertTrue(os.path.isdir(stale), "相对路径产物根不得被启动清扫")

    def test_sweep_skips_filesystem_root_without_scanning(self):
        # 对称钉:发布守卫拒绝文件系统根,启动清扫也必须整体跳过 —— 否则
        # PINVOU3_SESSION_ARTIFACTS=/ 会通过清扫验证、扫描(乃至删除)根下的
        # stage 目录。os.scandir 一旦被调用即失败:短路必须发生在扫描之前。
        def forbidden_scandir(*args, **kwargs):
            raise AssertionError("filesystem root must short-circuit before os.scandir")

        with patch.object(os, "scandir", side_effect=forbidden_scandir):
            server._sweep_stale_stage_dirs("/", now=time.time())

    def test_sweep_skips_reparse_points_and_symlink_entries(self):
        # 变异钉(镜像 fs-root 钉的 mock 模式):Windows junction 不是符号链接
        # (3.8 起 os.path.islink 对 junction 返回 False),rmtree 只拒绝 symlink,
        # 会直接删穿 junction 的 TARGET —— 删除前必须用发布守卫同一 reparse-bit
        # 判据跳过。三个假 DirEntry 一轮扫描分别钉住:
        #   (a) reparse 点 stage 条目 → rmtree 不得被调用(删掉 reparse 检查 → 红);
        #   (b) 无 reparse 位的同型对照条目 → rmtree 恰好一次(对照防止过度跳过);
        #   (c) 符号链接形状条目(is_dir(follow_symlinks=False)=False)→ 不删除
        #       (删掉 follow_symlinks=False kwarg → 假条目的 is_dir 在跟随语义下
        #       返回 True → rmtree 被调用 → 红,钉住 kwarg 确实传入)。
        class FakeStageEntry:
            def __init__(self, name, path, *, is_dir_lstat, is_symlink, reparse):
                self.name = name
                self.path = path
                self._is_dir_lstat = is_dir_lstat
                # 跟随语义视图:符号链接指向目录时 is_dir() 为 True(正是 kwarg
                # 缺失变异会走的分支)。
                self._is_dir_followed = is_dir_lstat or is_symlink
                self._st = SimpleNamespace(
                    st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT if reparse else 0,
                    st_mtime=time.time() - 2 * 3600,  # 超龄:删除判定只取决于 reparse/类型
                    st_mode=stat.S_IFDIR | 0o755,
                )

            def is_dir(self, follow_symlinks=True):
                return self._is_dir_followed if follow_symlinks else self._is_dir_lstat

            def stat(self, follow_symlinks=True):
                return self._st  # DirEntry 缓存 lstat:两种语义都返回同一份

        removed = []

        def recording_rmtree(path, *args, **kwargs):
            removed.append(path)

        entries = [
            FakeStageEntry(".gongwen-junction", "/fake/.gongwen-junction",
                           is_dir_lstat=True, is_symlink=False, reparse=True),
            FakeStageEntry(".gongwen-real-old", "/fake/.gongwen-real-old",
                           is_dir_lstat=True, is_symlink=False, reparse=False),
            FakeStageEntry(".gongwen-symlink", "/fake/.gongwen-symlink",
                           is_dir_lstat=False, is_symlink=True, reparse=False),
        ]
        junction, real_old, symlink = entries
        with tempfile.TemporaryDirectory() as root:
            with patch.object(os, "scandir", return_value=iter(entries)):
                with patch.object(server.shutil, "rmtree", side_effect=recording_rmtree):
                    server._sweep_stale_stage_dirs(root, now=time.time())
        self.assertNotIn(junction.path, removed, "junction/reparse 点条目不得被 rmtree")
        self.assertEqual(removed.count(real_old.path), 1, removed)
        self.assertNotIn(symlink.path, removed, "符号链接形状条目不得被 rmtree")

    def test_dangling_symlink_collision_takes_suffix(self):
        if os.name != "posix" or not hasattr(os, "symlink"):
            self.skipTest("symlink semantics required")
        with tempfile.TemporaryDirectory() as root:
            destination = os.path.join(root, "sessions", "controlled", "artifacts")
            os.makedirs(destination)
            link = os.path.join(destination, "session-fixture.docx")
            os.symlink(os.path.join(root, "missing-target.docx"), link)
            with patch.object(server, "_session_artifacts_dir", destination):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertTrue(result["ok"], result)
            self.assertEqual(
                Path(result["path"]).name,
                "session-fixture (2).docx",
                "悬空符号链接占用产物名时必须取下一个后缀",
            )
            self.assertTrue(os.path.islink(link), "悬空符号链接本身不得被替换或删除")
            self.assertFalse(
                os.path.exists(os.path.join(root, "missing-target.docx")),
                "不得通过悬空链接向目标路径写入",
            )
            self.assertTrue(Path(result["path"]).is_file())

    def test_returned_path_is_lexically_normalized(self):
        with tempfile.TemporaryDirectory() as root:
            raw = os.path.join(root, "sessions") + "/./" + os.path.join("controlled", "artifacts") + "//"
            with patch.object(server, "_session_artifacts_dir", raw):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertTrue(result["ok"], result)
            self.assertEqual(result["path"], os.path.normpath(result["path"]))
            self.assertNotIn("/./", result["path"])
            self.assertNotIn("//", result["path"])

    def test_stderr_keeps_backslashreplace_after_fresh_import(self):
        # 变异钉:reconfigure(encoding="utf-8") 不带 errors 会把 stderr 的
        # errors 重置为 "strict"(TextIOWrapper 缺省),异常信息里 GBK 解不出
        # 的 lone surrogate 路径会把诊断输出炸成 UnicodeEncodeError → -32603
        # internal error。删掉 server 顶部的 errors 参数,本测试以断言失败/
        # 代理写抛错变红。前提不满足时诚实跳过(与套件 skip 口径一致)。
        if not (hasattr(sys.stderr, "reconfigure")
                and getattr(sys.stderr, "encoding", None) == "utf-8"):
            self.skipTest("requires a reconfigurable utf-8 sys.stderr")
        fresh_name = MODULE_NAME + "_stderr_pin"
        spec = importlib.util.spec_from_file_location(fresh_name, SERVER_PATH)
        module = importlib.util.module_from_spec(spec)
        sys.modules[fresh_name] = module
        try:
            spec.loader.exec_module(module)
            self.assertEqual(sys.stderr.errors, "backslashreplace")
            # lone surrogate 诊断写 stderr 必须降级为转义文本,不得抛:
            sys.stderr.write("缩略图 \udcff\n")
            sys.stderr.flush()
        finally:
            sys.modules.pop(fresh_name, None)

    def test_utf8_stdio_is_enforced_cross_platform(self):
        # C/legacy POSIX locale + non-UTF-8 PYTHONIOENCODING must still serve
        # UTF-8 JSON-RPC (Chinese tools/list output and Chinese stdin input) —
        # and a full make_gongwen call must render a real .docx whose Chinese
        # title/body survive the hostile locale end to end (read back with
        # python-docx: it is a hard server dependency, so it is importable
        # whenever this suite runs at all).
        with tempfile.TemporaryDirectory() as root:
            artifacts = os.path.join(root, "sessions", "controlled", "artifacts")
            env = {
                **os.environ,
                "PYTHONIOENCODING": "ascii",
                "LC_ALL": "C",
                "LANG": "C",
                "PYTHONUTF8": "0",
                "PYTHONCOERCECLOCALE": "0",
            }
            # Filename stays ASCII: the hostile locale also degrades the
            # filesystem encoding; Chinese only travels via JSON-RPC and the
            # document body.
            requests = [
                {"jsonrpc": "2.0", "id": 1, "method": "initialize",
                 "params": {"clientInfo": {"name": "测试客户端", "version": "1"}}},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
                {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                 "params": {"name": "make_gongwen", "arguments": {
                     "filename": "utf8-roundtrip",
                     "文种": "通知",
                     "标题": "关于敌意locale中文往返的通知",
                     "主送机关": "测试组：",
                     "正文": "现将有关事项通知如下。\n一、中文正文第一段。\n（一）二级正文。\n",
                     "成文日期": "2026年11月26日",
                     "发文机关": "测试办公室",
                 }}},
            ]
            proc, messages = _mcp_subprocess(
                [f"--session-artifacts-dir={artifacts}"], requests, env=env
            )
            self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", errors="replace"))
            tools = messages.get(2, {}).get("result", {}).get("tools")
            self.assertTrue(tools, messages)
            self.assertEqual(tools[0]["name"], "make_gongwen")
            self.assertIn("公文", tools[0]["description"])
            payload = json.loads(messages[3]["result"]["content"][0]["text"])
            self.assertTrue(payload.get("ok"), payload)
            published = payload["path"]
            self.assertTrue(os.path.isfile(published), payload)
            from docx import Document  # noqa: E402 — server 硬依赖,能跑本套件即已可用
            document = Document(published)
            text = "\n".join(p.text for p in document.paragraphs)
            self.assertIn("中文正文第一段", text, "中文正文必须在敌意 locale 下完整落盘")
            self.assertIn("关于敌意locale中文往返的通知", text, "中文标题必须在敌意 locale 下完整落盘")


class GongwenPublishFallbackTest(_IsolatedTestCase):
    def test_non_eexist_link_errors_never_overwrite_existing_output(self):
        for err in (ENOTSUP, errno.EPERM, errno.EXDEV, errno.EACCES):
            with self.subTest(errno=err):
                with tempfile.TemporaryDirectory() as root:
                    existing = os.path.join(root, "result.docx")
                    with open(existing, "wb") as handle:
                        handle.write(b"ORIGINAL")
                    pending = os.path.join(root, "pending.docx")
                    with open(pending, "wb") as handle:
                        handle.write(b"NEW PAYLOAD")
                    with patch.object(os, "link", side_effect=OSError(err, os.strerror(err))):
                        out = server._publish_claim(pending, root, "result")
                    self.assertNotEqual(out, existing)
                    self.assertEqual(os.path.basename(out), "result (2).docx")
                    self.assertFalse(os.path.lexists(pending))
                    with open(existing, "rb") as handle:
                        self.assertEqual(handle.read(), b"ORIGINAL")
                    with open(out, "rb") as handle:
                        self.assertEqual(handle.read(), b"NEW PAYLOAD")

    def test_stage_unlink_failure_after_fallback_publish_still_succeeds(self):
        # Regression pin: the O_EXCL fallback's final unlink of the stage
        # pending must tolerate every OSError (e.g. a transient Windows
        # AV/indexer lock on the fresh file — exactly the link-less/sandbox
        # environments the fallback targets) instead of flipping a completed
        # publish into a reported failure and a colliding retry. The caller's
        # TemporaryDirectory cleanup removes the stage anyway, so the unlink
        # is redundant and must never mask success.
        with tempfile.TemporaryDirectory() as root:
            existing = os.path.join(root, "result.docx")
            with open(existing, "wb") as handle:
                handle.write(b"ORIGINAL")
            pending = os.path.join(root, "pending.docx")
            with open(pending, "wb") as handle:
                handle.write(b"NEW PAYLOAD")
            real_unlink = os.unlink

            def flaky_unlink(path, *args, **kwargs):
                if os.path.abspath(str(path)) == os.path.abspath(pending):
                    raise PermissionError(errno.EACCES, "fixture AV/indexer lock")
                return real_unlink(path, *args, **kwargs)

            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "unsupported")):
                with patch.object(os, "unlink", side_effect=flaky_unlink):
                    out = server._publish_claim(pending, root, "result")
            self.assertEqual(os.path.basename(out), "result (2).docx", out)
            self.assertTrue(os.path.isfile(out), out)
            with open(out, "rb") as handle:
                self.assertEqual(handle.read(), b"NEW PAYLOAD")
            with open(existing, "rb") as handle:
                self.assertEqual(handle.read(), b"ORIGINAL")

    def test_two_sequential_calls_on_linkless_fs_get_distinct_paths(self):
        with tempfile.TemporaryDirectory() as root:
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")
            with patch.object(server, "_session_artifacts_dir", root):
                with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link unsupported")):
                    first = server.make_gongwen(filename="result", **fields)
                    first_bytes = Path(first["path"]).read_bytes() if first["ok"] else b""
                    second_fields = {**fields, "正文": "第二次正文内容"}
                    second = server.make_gongwen(filename="result", **second_fields)
            self.assertTrue(first["ok"] and second["ok"], (first, second))
            self.assertNotEqual(first["path"], second["path"])
            self.assertEqual(Path(first["path"]).read_bytes(), first_bytes)
            self.assertIn("第二次正文内容", _docx_text(second["path"]))
            self.assertEqual(sorted(os.listdir(root)), sorted(["result.docx", "result (2).docx"]))

    def test_real_permission_error_from_open_propagates_without_spinning(self):
        real_open = os.open

        def deny_create(path, flags, *args, **kwargs):
            if flags & os.O_CREAT:
                raise PermissionError(errno.EACCES, "permission denied")
            return real_open(path, flags, *args, **kwargs)

        with tempfile.TemporaryDirectory() as root:
            pending = os.path.join(root, "pending.docx")
            with open(pending, "wb") as handle:
                handle.write(b"data")
            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "unsupported")):
                with patch.object(os, "open", side_effect=deny_create):
                    with self.assertRaises(PermissionError):
                        server._publish_claim(pending, root, "result")

            fields = dict(REQUEST["params"]["arguments"])
            with patch.object(server, "_session_artifacts_dir", os.path.join(root, "out")):
                with patch.object(os, "link", side_effect=OSError(errno.EPERM, "denied")):
                    with patch.object(os, "open", side_effect=deny_create):
                        failed = server.make_gongwen(**fields)
            self.assertFalse(failed["ok"], failed)
            self.assertEqual(os.listdir(os.path.join(root, "out")), [])

    def test_dangling_symlink_not_followed_on_linkless_fs(self):
        if os.name != "posix" or not hasattr(os, "symlink"):
            self.skipTest("symlink semantics required")
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "outside-missing-target")
            link = os.path.join(root, "result.docx")
            os.symlink(target, link)
            pending = os.path.join(root, "pending.docx")
            with open(pending, "wb") as handle:
                handle.write(b"payload")
            with patch.object(os, "link", side_effect=OSError(errno.EXDEV, "cross-device")):
                out = server._publish_claim(pending, root, "result")
            self.assertEqual(os.path.basename(out), "result (2).docx")
            self.assertTrue(os.path.islink(link))
            self.assertFalse(os.path.exists(target))

    def test_fallback_preflight_skips_dangling_symlink_without_open(self):
        # Windows CREATE_NEW follows a dangling symlink; the lexists preflight
        # must treat the candidate as occupied before os.open is called.
        with tempfile.TemporaryDirectory() as root:
            link = os.path.join(root, "result.docx")
            os.symlink(os.path.join(root, "missing-target.docx"), link)
            pending = os.path.join(root, "pending.docx")
            with open(pending, "wb") as handle:
                handle.write(b"payload")
            opened = []
            real_open = os.open

            def spy_open(path, flags, *args, **kwargs):
                opened.append(path)
                return real_open(path, flags, *args, **kwargs)

            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
                with patch.object(os, "open", side_effect=spy_open):
                    out = server._publish_claim(pending, root, "result")
            self.assertEqual(out, os.path.join(root, "result (2).docx"))
            self.assertEqual(opened, [out])
            self.assertTrue(os.path.islink(link))
            self.assertFalse(os.path.exists(os.path.join(root, "missing-target.docx")))

    def test_fallback_post_open_lstat_race_skips_swapped_candidate(self):
        # 变异钉:lexists 预检通过后、os.open 持有 fd 期间,候选名被并发换成
        # 悬空符号链接(Windows CREATE_NEW 会穿透创建链接目标,CPython
        # #160446)。open 后的 lstat 复核必须认出非普通文件、关闭 fd 并取下一
        # 个空位 —— 删掉该复核块,本测试必须变红(payload 写进被换掉的 inode,
        # 发布名停在候选上)。
        with tempfile.TemporaryDirectory() as root:
            candidate = os.path.join(root, "result.docx")
            link_target = os.path.join(root, "missing-target.docx")
            pending = os.path.join(root, "pending.docx")
            with open(pending, "wb") as handle:
                handle.write(b"FULL PAYLOAD")

            def open_fd_count():
                return len(os.listdir("/proc/self/fd"))

            captured = {}
            real_open = os.open

            def open_then_swap(path, flags, *args, **kwargs):
                fd = real_open(path, flags, *args, **kwargs)
                if os.path.abspath(str(path)) == os.path.abspath(candidate):
                    captured["fd"] = fd
                    # 返回前把新建文件换成悬空符号链接(模拟 open 前后竞态)。
                    os.remove(path)
                    os.symlink(link_target, path)
                return fd

            # lexists 一律 False:预检帮不上忙,必须靠 open 后的 lstat 复核兜底。
            fds_before = open_fd_count()
            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
                with patch.object(os.path, "lexists", return_value=False):
                    with patch.object(os, "open", side_effect=open_then_swap):
                        out = server._publish_claim(pending, root, "result")
            # 被污染的候选被跳过,发布落到下一个空位。
            self.assertEqual(os.path.basename(out), "result (2).docx", out)
            # 悬空链接本体保持原样:未被写穿、目标也从未被创建。
            self.assertTrue(os.path.islink(candidate), "候选处的悬空符号链接不得被替换")
            self.assertFalse(os.path.exists(candidate))
            self.assertFalse(os.path.exists(link_target), "不得通过悬空链接向目标写入")
            # 发布的文件带完整 payload。
            with open(out, "rb") as handle:
                self.assertEqual(handle.read(), b"FULL PAYLOAD")
            # fd 卫生:被放弃候选的 fd 必须已关闭(/proc/self/fd 计数复原;
            # 无 /proc 的平台退回 EBADF 探测)。
            self.assertIn("fd", captured, "spy 必须捕获到被污染候选的 fd")
            if os.path.isdir("/proc/self/fd"):
                self.assertEqual(open_fd_count(), fds_before, "放弃候选的 fd 泄漏")
            else:
                try:
                    os.close(captured["fd"])
                except OSError:
                    pass
                else:
                    self.fail("放弃候选的 fd 必须已由 server 关闭")

    def test_fallback_post_open_lstat_failure_abandons_candidate_and_closes_fd(self):
        # 变异钉:fd_owned 标志初始化若被改坏(如 fd_owned = False),lstat 抛错
        # 的放弃路径不再走 except BaseException 里的 os.close → fd 泄漏。原套件
        # 在该变异下全绿(缺口)。镜像 post-open-lstat-race 测试的 os.open spy +
        # /proc/self/fd 记账(无 /proc 平台退回 EBADF 探测),但强制 os.lstat 对
        # 候选抛错一次:候选必须被放弃、fd 关闭、无可见残留,发布以注入错误优雅失败。
        with tempfile.TemporaryDirectory() as root:
            candidate = os.path.join(root, "result.docx")
            pending = os.path.join(root, "pending.docx")
            Path(pending).write_bytes(b"PAYLOAD")

            def open_fd_count():
                return len(os.listdir("/proc/self/fd"))

            captured = {}
            real_open = os.open
            real_lstat = os.lstat

            def spy_open(path, flags, *args, **kwargs):
                fd = real_open(path, flags, *args, **kwargs)
                if os.path.abspath(str(path)) == os.path.abspath(candidate):
                    captured["fd"] = fd
                return fd

            def lstat_raises_for_candidate(path, *args, **kwargs):
                if os.path.abspath(str(path)) == os.path.abspath(candidate):
                    raise OSError(errno.EIO, "fixture lstat failure")
                return real_lstat(path, *args, **kwargs)

            fds_before = open_fd_count()
            # lexists 一律 False:预检短路,唯一在飞的 lstat 就是 open 后的复核。
            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
                with patch.object(os.path, "lexists", return_value=False):
                    with patch.object(os, "open", side_effect=spy_open):
                        with patch.object(os, "lstat",
                                          side_effect=lstat_raises_for_candidate):
                            with self.assertRaises(OSError) as ctx:
                                server._publish_claim(pending, root, "result")
            self.assertIn("fixture lstat failure", str(ctx.exception))
            self.assertFalse(os.path.lexists(candidate), "放弃的候选不得留下可见残留")
            self.assertEqual(os.listdir(root), ["pending.docx"], os.listdir(root))
            self.assertIn("fd", captured, "spy 必须捕获到候选的 fd")
            if os.path.isdir("/proc/self/fd"):
                self.assertEqual(open_fd_count(), fds_before, "lstat 失败路径的 fd 泄漏")
            else:
                try:
                    os.close(captured["fd"])
                except OSError:
                    pass
                else:
                    self.fail("候选的 fd 必须已由 server 关闭")

    def test_partial_fallback_copy_removes_claimed_output(self):
        with tempfile.TemporaryDirectory() as root:
            pending = os.path.join(root, "pending.docx")
            with open(pending, "wb") as handle:
                handle.write(b"complete payload")
            real_copy = server.shutil.copyfileobj

            def partial_copy(source, dest, length=0):
                dest.write(b"half")
                raise OSError("injected copy failure")

            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "unsupported")):
                with patch.object(server.shutil, "copyfileobj", side_effect=partial_copy):
                    with self.assertRaises(OSError):
                        server._publish_claim(pending, root, "result")
            self.assertEqual(os.listdir(root), ["pending.docx"])

    def test_eight_threads_linkless_fs_produce_distinct_intact_artifacts(self):
        with tempfile.TemporaryDirectory() as root:
            dest = os.path.join(root, "artifacts")
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")
            with patch.object(server, "_session_artifacts_dir", dest):
                with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
                    with ThreadPoolExecutor(max_workers=8) as pool:
                        futures = [
                            pool.submit(
                                server.make_gongwen,
                                filename="race",
                                **{**fields, "正文": f"线程专属正文标记{i}号"},
                            )
                            for i in range(8)
                        ]
                        results = [f.result(timeout=30) for f in futures]
            self.assertTrue(all(r["ok"] for r in results), results)
            paths = [r["path"] for r in results]
            self.assertEqual(len(set(paths)), 8)
            for i, path in enumerate(paths):
                self.assertIn(f"线程专属正文标记{i}号", _docx_text(path))
            entries = os.listdir(dest)
            self.assertEqual(len(entries), 8, entries)
            self.assertTrue(all(name.endswith(".docx") for name in entries), entries)

    def test_eight_threads_hardlink_fs_publish_distinct_paths(self):
        with tempfile.TemporaryDirectory() as root:
            dest = os.path.join(root, "artifacts")
            fields = dict(REQUEST["params"]["arguments"])
            fields.pop("filename")
            with patch.object(server, "_session_artifacts_dir", dest):
                with ThreadPoolExecutor(max_workers=8) as pool:
                    futures = [
                        pool.submit(
                            server.make_gongwen,
                            filename="hardlink-race",
                            **{**fields, "正文": f"硬链接并发标记{i}号"},
                        )
                        for i in range(8)
                    ]
                    results = [f.result(timeout=30) for f in futures]
            self.assertTrue(all(r["ok"] for r in results), results)
            paths = [r["path"] for r in results]
            self.assertEqual(len(set(paths)), 8)
            for i, path in enumerate(paths):
                self.assertIn(f"硬链接并发标记{i}号", _docx_text(path))
            self.assertEqual(len(os.listdir(dest)), 8, os.listdir(dest))


class GongwenFlagParsingAndStartupTest(_IsolatedTestCase):
    def test_parse_session_artifacts_arg_forms_and_passthrough(self):
        parse = server._parse_session_artifacts_arg
        self.assertIsNone(parse([]))
        self.assertEqual(parse(["--session-artifacts-dir=/abs/path"]), "/abs/path")
        self.assertEqual(parse(["--session-artifacts-dir", "/abs/path"]), "/abs/path")
        self.assertEqual(
            parse(["--unknown-flag", "value", "--session-artifacts-dir=/abs/path", "--other=1"]),
            "/abs/path",
        )
        self.assertEqual(parse(["--session-artifacts-dir", "/tmp/dir with spaces"]), "/tmp/dir with spaces")
        self.assertEqual(parse(["--session-artifacts-dir=-leading-dash"]), "-leading-dash")
        # Short-truncation cutoff (shorter than 4 chars is not a near-miss):
        # --s/--se/--ses pass through silently, same as the --foo/--baz lane.
        self.assertEqual(
            parse(["--s=/x", "--se=/x", "--ses=/x", "--session-artifacts-dir=/abs/path"]),
            "/abs/path",
        )
        # add_help=False: --help passes through without printing help or exiting.
        self.assertIsNone(parse(["--help"]))

    def test_parse_rejects_empty_and_whitespace_values(self):
        for argv in (
            ["--session-artifacts-dir="],
            ["--session-artifacts-dir=   "],
            ["--session-artifacts-dir", ""],
        ):
            with self.subTest(argv=argv):
                with self.assertRaises(ValueError):
                    server._parse_session_artifacts_arg(argv)
        with self.assertRaises(SystemExit) as ctx:
            server._parse_session_artifacts_arg(["--session-artifacts-dir"])
        # Exit-code contract: startup failures must exit exactly 2.
        self.assertEqual(ctx.exception.code, 2)

    def test_parse_rejects_abbreviated_and_typoed_flag(self):
        # allow_abbrev=False rejects prefix abbreviations; the unknown-arg scan
        # also rejects near-miss spellings. Both must fail fast with
        # SystemExit(2) instead of being silently swallowed into a publish
        # into the env/default root.
        for argv in (
            ["--session-artif=/abs/path"],
            ["--session-artifact-dir=/abs/path"],
            ["--session-artifacts=/abs/path"],
            ["--session-arti=/abs/path"],
            ["--session_artifacts_dir=/abs/path"],
            ["--sessions-artifacts-dir=/abs/path"],
            ["-session-artifacts-dir=/abs/path"],
            ["--SESSION-ARTIFACTS-DIR=/abs/path"],
            ["--sesion-artifacts-dir=/abs/path"],
            # Short truncations slipped past both earlier rules and were
            # silently swallowed into the env/default root; any canonical-name
            # prefix of >= 4 chars is now rejected (--session/--session-arti
            # are covered by the prefix list, pinned here against regression).
            ["--sess=/x"],
            ["--sessio=/x"],
            ["--session"],
            ["--session-arti=x"],
            # Rule-isolating vectors (difflib-measured): --sessions hits rule ①
            # only (ratio ≈ 0.55 < 0.6, not a canonical prefix);
            # --artifacts-dir / --sesssion-artifacts-dir hit rule ③ only
            # (ratios ≈ 0.76 / 0.98 ≥ 0.6, no session* prefix, no canonical
            # prefix). Removing a rule must turn exactly its vectors red while
            # the others stay green.
            ["--sessions=/x"],
            ["--artifacts-dir=/x"],
            ["--sesssion-artifacts-dir=/x"],
        ):
            with self.subTest(argv=argv):
                with self.assertRaises(SystemExit) as ctx:
                    server._parse_session_artifacts_arg(argv)
                self.assertEqual(ctx.exception.code, 2)
        # The correctly spelled flag still works in both forms.
        self.assertEqual(
            server._parse_session_artifacts_arg(["--session-artifacts-dir=/abs/path"]),
            "/abs/path",
        )
        self.assertEqual(
            server._parse_session_artifacts_arg(["--session-artifacts-dir", "/abs/path"]),
            "/abs/path",
        )
        # The rejection message names the flag only; the configured value must
        # never be echoed back (it may be a private path).
        import contextlib
        import io

        for token in ("--sessions=/secret/quiet-value", "--artifacts-dir=/secret/quiet-value"):
            name = token.split("=", 1)[0]
            buf = io.StringIO()
            with contextlib.redirect_stderr(buf):
                with self.assertRaises(SystemExit) as ctx:
                    server._parse_session_artifacts_arg([token])
            self.assertEqual(ctx.exception.code, 2)
            text = buf.getvalue()
            self.assertIn("Unknown flag: %s" % name, text)
            self.assertNotIn("quiet-value", text, "拒绝消息不得回显配置值: %r" % text)

    def _assert_startup_rejected(self, args, env=None):
        proc = subprocess.Popen(
            [sys.executable, "-B", str(SERVER_PATH), *args],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        try:
            # stdin pipe stays open: a server that reads stdin would block instead
            # of exiting, and wait(timeout=5) would raise TimeoutExpired.
            rc = proc.wait(timeout=15)
            # Exit-code contract: startup failures must exit exactly 2.
            self.assertEqual(rc, 2, "expected fail-fast startup exit 2")
            stderr = proc.stderr.read().decode("utf-8", errors="replace")
            self.assertTrue(stderr.strip(), "expected concise error on stderr")
            return stderr
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                if stream:
                    stream.close()

    def test_startup_fail_fast_on_invalid_flag_values(self):
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "outside")
            os.makedirs(target)
            link_artifacts = os.path.join(root, "sessions", "linked", "artifacts")
            os.makedirs(os.path.dirname(link_artifacts))
            _directory_redirect(link_artifacts, target)
            # rc=2 之外还钉住精确类别文本(#940 生产者按 stderr 类别分派):
            # invalid/空值 → "invalid or relative path",重定向 → "redirected path"。
            cases = [
                (["--session-artifacts-dir=relative/bad"], "invalid or relative path"),
                (["--session-artifacts-dir", "relative/bad"], "invalid or relative path"),
                (["--session-artifacts-dir="], "invalid or relative path"),
                (["--session-artifacts-dir=   "], "invalid or relative path"),
                ([f"--session-artifacts-dir={link_artifacts}"], "redirected path"),
            ]
            for args, category in cases:
                with self.subTest(args=args):
                    stderr = self._assert_startup_rejected(args)
                    self.assertIn(category, stderr, stderr)
                    self.assertNotIn(target, stderr, "启动错误不得泄露配置路径")
                    self.assertNotIn(link_artifacts, stderr, "启动错误不得泄露配置路径")
            # Abbreviated / typo'd flags fail fast too (the value itself is
            # a valid directory; rejection is solely the misspelled flag, so
            # stderr carries the "Unknown flag" line, not a path category).
            for args in (
                [f"--session-artif={target}"],
                [f"--session-artifact-dir={target}"],
                [f"--session_artifacts_dir={target}"],
            ):
                with self.subTest(args=args):
                    stderr = self._assert_startup_rejected(args)
                    self.assertNotIn(target, stderr, "启动错误不得泄露配置路径")
            self.assertEqual(os.listdir(target), [])

    def test_startup_rejects_filesystem_root_artifacts_dir(self):
        # 启动级对称钉(与 in-process fs-root 钉配套):--session-artifacts-dir=/
        # 必须 rc=2 + 精确类别文本 "invalid or relative path",且守卫在 makedirs
        # 之前词法拒绝 —— 根目录不得新增任何条目。删除 session == directory 守卫
        # 的变异下,server 会正常起服务并等 stdin,本测试以超时变红。
        before = set(os.listdir("/"))
        stderr = self._assert_startup_rejected(["--session-artifacts-dir=/"])
        self.assertIn("invalid or relative path", stderr)
        self.assertEqual(set(os.listdir("/")), before, "启动守卫不得改动文件系统根目录")

    def test_startup_rejects_flag_rule_isolated_vectors(self):
        # 规则隔离启动钉:--sessions(仅规则①:session* 前缀命中;ratio<0.6、
        # 非规范名前缀)与 --artifacts-dir(仅规则③:ratio≥0.6)都必须 rc=2,
        # stderr 只报旗标名,值处与 env 回退根都不得落盘。删除对应规则的变异下,
        # 对应向量会被静默吞进 env/默认根 → 本测试变红。
        with tempfile.TemporaryDirectory() as root:
            env_root = os.path.join(root, "env", "artifacts")
            os.makedirs(env_root)
            value = os.path.join(root, "rule-vector-value")
            env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": env_root}
            for args in ([f"--sessions={value}"], [f"--artifacts-dir={value}"]):
                with self.subTest(args=args):
                    stderr = self._assert_startup_rejected(args, env=env)
                    self.assertIn("Unknown flag: %s" % args[0].split("=", 1)[0], stderr)
                    self.assertNotIn(value, stderr, "启动错误不得回显配置路径")
                    self.assertFalse(os.path.lexists(value), "被拒绝旗标的值处不得建目录")
            self.assertEqual(os.listdir(env_root), [], "被拒绝旗标不得静默落进 env 根")

    def test_startup_rejects_short_truncation_flag_without_creating_dir(self):
        # 短截断启动钉:--sess/--sessio 一类截断此前会静默吞进 env 根 —— 现在
        # ≥4 字符的规范名前缀一律 fail-fast(rc=2),stderr 只报旗标名、不回显
        # 值,且值处与 env 回退根都不得落盘。
        with tempfile.TemporaryDirectory() as root:
            env_root = os.path.join(root, "env", "artifacts")
            os.makedirs(env_root)
            sess_value = os.path.join(root, "sess-value")
            env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": env_root}
            for args in ([f"--sess={sess_value}"], [f"--sessio={sess_value}"]):
                with self.subTest(args=args):
                    stderr = self._assert_startup_rejected(args, env=env)
                    self.assertIn("Unknown flag: %s" % args[0].split("=", 1)[0], stderr, stderr)
                    self.assertNotIn(sess_value, stderr, "启动错误不得回显配置路径")
                    self.assertFalse(os.path.lexists(sess_value), "被拒绝旗标的值处不得建目录")
            self.assertEqual(os.listdir(env_root), [], "被拒绝旗标不得静默落进 env 根")

    def test_startup_creation_failed_category_for_file_parent(self):
        # NotADirectoryError/FileExistsError 一类创建失败必须归入 creation
        # failed 类别(不折叠成 invalid),rc=2、stderr 只带类别、不回显配置路径。
        with tempfile.TemporaryDirectory() as root:
            parent = os.path.join(root, "file.txt")
            with open(parent, "wb") as handle:
                handle.write(b"not a directory")
            stderr = self._assert_startup_rejected(
                ["--session-artifacts-dir=%s" % os.path.join(parent, "subdir")]
            )
            self.assertIn("creation failed", stderr, stderr)
            self.assertNotIn(parent, stderr, "启动错误不得泄露配置路径")

    def test_default_root_resolves_under_home_when_no_flag_or_env(self):
        # 默认根解析钉:无旗标、无 PINVOU3_SESSION_ARTIFACTS 时,真实启动路径
        # 必须落进 _session_artifacts_root 的内联缺省计算 <home>/.pinvou3/
        # sessions/default/artifacts,且绝不写真实主目录。
        with tempfile.TemporaryDirectory() as home:
            env = {k: v for k, v in os.environ.items() if k != "PINVOU3_SESSION_ARTIFACTS"}
            env["HOME"] = home
            if os.name == "nt":
                env["USERPROFILE"] = home
            request = {
                **REQUEST,
                "params": {
                    **REQUEST["params"],
                    "arguments": {**REQUEST["params"]["arguments"],
                                  "filename": "default-root-pin"},
                },
            }
            proc, messages = _mcp_subprocess([], [*INIT_MESSAGES, request], env=env)
            self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", errors="replace"))
            payload = json.loads(messages[2]["result"]["content"][0]["text"])
            self.assertTrue(payload["ok"], payload)
            expected = os.path.join(
                home, ".pinvou3", "sessions", "default", "artifacts", "default-root-pin.docx"
            )
            self.assertEqual(payload["path"], expected, payload)
            self.assertIn("请核实会话归属。", _docx_text(expected))
            leaked = os.path.join(
                os.path.expanduser("~"), ".pinvou3", "sessions", "default", "artifacts",
                "default-root-pin.docx",
            )
            self.assertFalse(os.path.lexists(leaked), "默认根调用不得写真实主目录")

    def test_startup_space_form_path_with_spaces_creates_and_serves(self):
        with tempfile.TemporaryDirectory() as root:
            artifacts = os.path.join(root, "sessions", "session with spaces", "artifacts dir")
            fallback = os.path.join(root, "fallback")
            self.assertFalse(os.path.exists(artifacts))
            request = {
                **REQUEST,
                "params": {
                    **REQUEST["params"],
                    "arguments": {**REQUEST["params"]["arguments"], "filename": "space-doc"},
                },
            }
            proc, messages = _mcp_subprocess(
                ["--session-artifacts-dir", artifacts],
                [*INIT_MESSAGES, request],
                env={**os.environ, "PINVOU3_SESSION_ARTIFACTS": fallback},
            )
            self.assertEqual(
                proc.returncode,
                0,
                proc.stderr.decode("utf-8", errors="replace"),
            )
            payload = json.loads(messages[2]["result"]["content"][0]["text"])
            self.assertTrue(payload["ok"], payload)
            expected = os.path.normpath(os.path.join(artifacts, "space-doc.docx"))
            self.assertEqual(payload["path"], expected)
            self.assertTrue(os.path.isfile(expected))
            self.assertIn("请核实会话归属。", _docx_text(expected))
            self.assertFalse(os.path.exists(fallback))

    def test_startup_sweep_uses_resolved_root_and_flag_overrides_env(self):
        with tempfile.TemporaryDirectory() as root:
            flag_root = os.path.join(root, "flag", "artifacts")
            env_root = os.path.join(root, "env", "artifacts")
            os.makedirs(flag_root)
            os.makedirs(env_root)
            old = time.time() - 2 * 3600
            flag_stale = os.path.join(flag_root, ".gongwen-stale")
            env_stale_in_flag_run = os.path.join(env_root, ".gongwen-stale")
            for stale in (flag_stale, env_stale_in_flag_run):
                os.mkdir(stale)
                os.utime(stale, (old, old))
            env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": env_root}
            proc, _ = _mcp_subprocess([f"--session-artifacts-dir={flag_root}"], [], env=env)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertFalse(os.path.exists(flag_stale), "启动清扫应回收旗标根里的超龄 stage")
            self.assertTrue(os.path.exists(env_stale_in_flag_run), "旗标设置时不得清扫 env 回退根")

            proc2, _ = _mcp_subprocess([], [], env=env)
            self.assertEqual(proc2.returncode, 0, proc2.stderr)
            self.assertFalse(os.path.exists(env_stale_in_flag_run), "未给旗标时启动清扫应回收 env 根的残留")


if __name__ == "__main__":
    unittest.main()
