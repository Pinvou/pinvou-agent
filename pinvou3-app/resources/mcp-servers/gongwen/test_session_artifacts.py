import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import docx


PACKAGE = Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE))
import gbt9704_styles  # noqa: E402
import server  # noqa: E402
RUNNER = (
    PACKAGE.parents[2]
    / "src-tauri/resources/common/bundle/mcp-servers/python_dependency_runner.py"
)
REQUEST = {
    "jsonrpc": "2.0",
    "id": 1,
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


def generate(artifacts, fallback, filename=REQUEST["params"]["arguments"]["filename"]):
    request = {
        **REQUEST,
        "params": {
            **REQUEST["params"],
            "arguments": {**REQUEST["params"]["arguments"], "filename": filename},
        },
    }
    response = subprocess.run(
        [
            sys.executable,
            "-I",
            "-S",
            "-B",
            str(RUNNER),
            str(Path(docx.__file__).resolve().parent.parent),
            str(PACKAGE / "server.py"),
            f"--session-artifacts-dir={artifacts}",
        ],
        input=json.dumps(request) + "\n",
        env={**os.environ, "PINVOU3_SESSION_ARTIFACTS": str(fallback)},
        encoding="utf-8",
        capture_output=True,
        check=True,
        timeout=30,
    )
    result = json.loads(response.stdout)
    return json.loads(result["result"]["content"][0]["text"])


class GongwenSessionArtifactsTest(unittest.TestCase):
    def test_managed_connector_publishes_only_in_its_own_session(self):
        with tempfile.TemporaryDirectory() as root:
            sessions = Path(root) / "sessions"
            first = sessions / "controlled-a" / "artifacts"
            second = sessions / "controlled-b" / "artifacts"
            fallback = sessions / "default" / "artifacts"
            destinations = [first, second]
            for directory in destinations:
                directory.parent.mkdir(parents=True)

            for destination in destinations:
                result = generate(destination, fallback)
                self.assertTrue(result["ok"], result)
                published = destination / "session-fixture.docx"
                self.assertEqual(Path(result["path"]), published)
                self.assertEqual(list(destination.iterdir()), [published])
                with zipfile.ZipFile(published) as document:
                    self.assertIn("请核实会话归属。", document.read("word/document.xml").decode())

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

    def test_managed_connector_does_not_fall_back_when_session_is_unavailable(self):
        with tempfile.TemporaryDirectory() as root:
            blocked = Path(root) / "unavailable"
            blocked.write_text("blocked directory", encoding="utf-8")
            result = generate(blocked / "artifacts", Path(root) / "default")
            self.assertFalse(result["ok"], result)
            self.assertNotIn("path", result)
            self.assertEqual(list(Path(root).iterdir()), [blocked])


def _directory_redirect(path, target):
    if os.name == "nt":
        # A directory junction exercises the reparse-point check without
        # requiring the Windows symbolic-link privilege on the test runner.
        import _winapi

        _winapi.CreateJunction(target, path)
    else:
        os.symlink(target, path, target_is_directory=True)


class GongwenStagingGuardTest(unittest.TestCase):
    """In-process pins for the staging guards duplicated from the pptx writer:
    redirected session/artifact directories must be rejected, and a partial
    render must leave nothing (neither half-written documents nor the .gongwen-
    stage directory) in the managed inventory before a clean retry publishes."""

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
            self.assertEqual(
                os.listdir(root), [], "相对路径配置不得在进程当前目录建目录或落盘"
            )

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

            def render_then_fail(_fields, path):
                with open(path, "wb") as handle:
                    handle.write(b"incomplete docx")
                staged = os.listdir(destination)
                self.assertTrue(
                    staged and all(name.startswith(".gongwen-") for name in staged),
                    f"render must run inside the hidden stage directory: {staged}",
                )
                raise OSError("fixture write failure after partial output")

            with patch.object(server, "_session_artifacts_dir", destination):
                with patch.object(
                    gbt9704_styles, "render_gongwen", side_effect=render_then_fail
                ):
                    failed = server.make_gongwen(filename="result", **fields)
                self.assertFalse(failed["ok"], failed)
                self.assertEqual(
                    os.listdir(destination),
                    [],
                    "半成品文档或残留 stage 目录不得留在产物目录",
                )
                recovered = server.make_gongwen(filename="result", **fields)
            self.assertTrue(recovered["ok"], recovered)
            self.assertEqual(os.listdir(destination), ["result.docx"])

    def test_relocated_sessions_root_is_supported(self):
        # Positive control for the redirect guards (mirror of the pptx 3f pin):
        # the trust anchor is the sessions root itself, so relocating everything
        # ABOVE it must stay allowed. Without this pin a future tightening of
        # the guard to "reject all redirects" would keep this suite green.
        with tempfile.TemporaryDirectory() as root:
            target = os.path.join(root, "relocated-sessions")
            sessions = os.path.join(root, "sessions")
            os.mkdir(target)
            _directory_redirect(sessions, target)
            destination = os.path.join(sessions, "controlled", "artifacts")
            with patch.object(server, "_session_artifacts_dir", destination):
                result = server.make_gongwen(**REQUEST["params"]["arguments"])
            self.assertTrue(result["ok"], result)
            self.assertEqual(
                Path(result["path"]),
                Path(destination) / "session-fixture.docx",
                result,
            )
            published = Path(target) / "controlled" / "artifacts" / "session-fixture.docx"
            self.assertTrue(published.is_file())

    def test_stale_stage_dir_sweep(self):
        with tempfile.TemporaryDirectory() as root:
            stale = os.path.join(root, ".gongwen-stale")
            fresh = os.path.join(root, ".gongwen-fresh")
            keep = os.path.join(root, "result.docx")
            for directory in (stale, fresh):
                os.mkdir(directory)
            old = time.time() - 2 * 3600
            os.utime(stale, (old, old))
            with open(keep, "wb") as handle:
                handle.write(b"document")
            server._sweep_stale_stage_dirs(root, now=time.time())
            self.assertFalse(os.path.exists(stale), "超龄 stage 目录应被回收")
            self.assertTrue(os.path.isdir(fresh), "新鲜 stage 目录不得被误删")
            self.assertTrue(os.path.isfile(keep), "非 stage 前缀的产物不得被动")

    def test_trailing_separator_artifact_directory_is_rejected(self):
        # 回归钉:os.lstat 对「path/」「path/.」会解析(跟随)末组件,dirname 又会
        # 剥掉尾随分隔符 —— 不先做词法归一,符号链接重定向可借尾随分隔符绕过
        # 守卫,产物被写进重定向目标。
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
                self.assertEqual(
                    os.listdir(target), [], "尾随分隔符不得绕过重定向守卫: %r" % suffix
                )

    def test_trailing_separator_session_directory_is_rejected(self):
        # dirname 会剥掉尾随分隔符:带尾斜杠的会话目录让 dirname 指向产物目录
        # 本身,父级(符号链接的会话目录)从未被 lstat 检查 —— 归一后必须原样拒绝。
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
            self.assertEqual(os.listdir(target), [], "尾随分隔符不得绕过会话目录守卫")

    def test_publish_claim_takes_next_free_name(self):
        # 撞名发布的原子占位:可见名已被占用(含并发进程抢先)时不得覆盖,
        # 必须按 _unique_path 同一序列落到下一个空位。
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
                self.assertEqual(
                    handle.read(), b"previous artifact", "已发布产物不得被覆盖"
                )

    def test_sweep_does_not_follow_symlinked_artifacts_root(self):
        # 启动清扫必须在根验证之后:符号链接的产物根会让扫描落进本会话并不
        # 拥有的真实目录(链接 TARGET),把别人的 stage 残留当成自己的删掉。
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
        # 相对路径根依赖未经守卫的启动 cwd,同样不得被启动清扫。
        with tempfile.TemporaryDirectory() as root:
            stale_root = os.path.join(root, "rel-artifacts")
            stale = os.path.join(stale_root, ".gongwen-stale")
            os.makedirs(stale)
            old = time.time() - 2 * 3600
            os.utime(stale, (old, old))
            cwd = os.getcwd()
            os.chdir(root)
            try:
                server._sweep_stale_stage_dirs("rel-artifacts", now=time.time())
            finally:
                os.chdir(cwd)
            self.assertTrue(os.path.isdir(stale), "相对路径产物根不得被启动清扫")

    def test_dangling_symlink_collision_takes_suffix(self):
        # Mirror of the pptx 3h pin for this server's own _unique_path
        # hardening: a dangling symlink occupying the output name must take
        # the (2) suffix and never be followed. exists() is False for the
        # broken link, so reverting lexists would let os.replace clobber the
        # link and follow nothing — but the link itself would be destroyed
        # instead of preserved, and the suffix contract broken.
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
                "悬空符号链接占用产物名时必须取 (2) 后缀",
            )
            self.assertTrue(
                os.path.islink(link), "悬空符号链接本身不得被替换或删除"
            )
            self.assertFalse(
                os.path.exists(os.path.join(root, "missing-target.docx")),
                "不得通过悬空链接向目标路径写入",
            )
            self.assertTrue(Path(result["path"]).is_file())


if __name__ == "__main__":
    unittest.main()
