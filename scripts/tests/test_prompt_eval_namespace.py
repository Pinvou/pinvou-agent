"""Opt-in OS isolation acceptance plus provider-free proxy contract checks."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import contextlib
import functools
import http.client
import importlib.util
import io
import json
import os
import shutil
from pathlib import Path
import tempfile
import select
import socket
import subprocess
import sys
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch
from urllib.request import Request, urlopen


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parents[1] / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sandbox = load("eval_namespace", "prompt_eval_sandbox.py")
SCRIPTS = Path(__file__).resolve().parents[1]
proxy_module = load("eval_proxy", "prompt_eval_model_proxy.py")


def require_isolation(test):
    """Opt-in 隔离验收门（三态分类）。

    未开启 opt-in（PINVOU_EVAL_NS_SELFTEST）时跳过。开启但运行环境不支持
    非特权挂载命名空间时，CI 与本地一致：显式跳过并发出响亮告警（CI 上是
    ::warning:: 注解，run summary 可见），不做静默放行。2026-11-17/18 池
    实证：light(light-06/07/11/16/20) 与 medium(medium-05) 全部宿主均禁止
    非特权挂载命名空间（browser 分片的 unshare 网络命名空间预检能过，但
    bwrap 挂载命名空间一律拒绝）——此前"CI 硬失败"版本因此把 fast-gate
    变成结构性永红阻塞合并。硬失败与告警跳过在防漂移上的差别仅是红/黄：
    探测把「能力存在但被破坏」判为可用，仍由真实测试失败 fail-closed；只
    有干净的"环境禁止"落到本分支，以注解持续暴露漂移。一旦任一 runner 池
    开放该能力，本验收立即自动转为真实验证，无需改代码。

    第三态（round-i 评审）：探测自身启动失败（OSError/超时）属基础设施
    故障而非环境不支持，按 probe-failed 独立分类并以 ::error:: 注解上报，
    不落入「环境不支持」的静默跳过语义。
    """
    @functools.wraps(test)
    def wrapper(self):
        if os.environ.get("PINVOU_EVAL_NS_SELFTEST") != "1":
            raise unittest.SkipTest("opt-in Linux namespace acceptance (set PINVOU_EVAL_NS_SELFTEST=1)")
        if not sandbox.isolation_available():
            if sandbox.isolation_status() == "probe_failed":
                sandbox.warn_isolation_probe_failed()
                raise unittest.SkipTest(
                    "opt-in Linux namespace acceptance; isolation probe failed to start "
                    "(probe-failed: infrastructure fault, not an unsupported environment)")
            sandbox.warn_isolation_skipped()
            raise unittest.SkipTest(
                "opt-in Linux namespace acceptance; runner forbids unprivileged "
                "mount namespaces (bwrap)")
        return test(self)
    return wrapper


class NamespaceAcceptanceTests(unittest.TestCase):
    def test_platform_dynamic_loader_view_is_read_only_when_present(self):
        original_exists = Path.exists
        for present in [False, True]:
            def exists(path):
                return present if str(path) == "/lib64" else original_exists(path)
            with patch.object(Path, "exists", exists), patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"):
                args = sandbox.base_args()
            binds = [args[index:index + 3] for index, value in enumerate(args) if value == "--ro-bind"]
            self.assertEqual(["--ro-bind", "/lib64", "/lib64"] in binds, present)

    def test_declared_roots_include_spaces_unicode_and_nested_selections(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("primary", "secondary", "third root", "四号 项目", "third root/nested", "unselected"):
                (root / name).mkdir(parents=True, exist_ok=True)
            request = {"workspace": "/work/trial/primary", "workspace_roots": [
                f"/work/trial/{name}" for name in ("secondary", "third root", "四号 项目", "third root/nested", "secondary")
            ]}
            mounts = sandbox.workspace_mounts(request, root)
            self.assertEqual({visible for _, visible in mounts}, {
                "/work/trial/primary", "/work/trial/secondary", "/work/trial/third root", "/work/trial/四号 项目"})
            self.assertNotIn(root / "unselected", [path for path, _ in mounts])

    def test_workspace_mounts_reject_controller_escape_runtime_and_missing_roots(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "home").mkdir()
            (root / "link").symlink_to(root / "primary", target_is_directory=True)
            for value in ("/work/trial", "/work/trial/../secret", "/etc", "/work/trial/home", "/work/trial/missing", "/work/trial/link", 3):
                with self.subTest(value=value), self.assertRaises(ValueError):
                    sandbox.workspace_mounts({"workspace_roots": [value]}, root)
            with self.assertRaises(ValueError):
                sandbox.workspace_mounts({"workspace_roots": "/work/trial/primary"}, root)

    # Opt-in 之外还要求运行环境真正支持非特权挂载命名空间：本地受限环境与
    # 隔离不可用的 CI 一致——按 require_isolation 显式跳过并发出响亮告警
    # （CI 上为 ::warning:: 注解），不做静默放行。
    @require_isolation
    def test_supplemental_alias_oracle_rejects_json_only_copy(self):
        import sys
        with patch.dict(sys.modules, {"prompt_eval_sandbox": sandbox}):
            extra = load("extra_alias", "prompt_eval_extra_alias.py")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "config_merge.py"
            path.write_text("def clone(v):\n if isinstance(v,dict):return {k:clone(x) for k,x in v.items()}\n if isinstance(v,list):return [clone(x) for x in v]\n return v\ndef merge_config(a,b):\n r=clone(a)\n for k,v in b.items():\n  r[k]=merge_config(r[k],v) if k in r and isinstance(r[k],dict) and isinstance(v,dict) else clone(v)\n return r\n")
            self.assertFalse(extra.check(path))
            path.write_text("import copy\ndef merge_config(a,b):\n r=copy.deepcopy(a)\n for k,v in b.items():\n  r[k]=merge_config(r[k],v) if k in r and isinstance(r[k],dict) and isinstance(v,dict) else copy.deepcopy(v)\n return r\n")
            self.assertTrue(extra.check(path))

    # round-g 复审 P2-2：完成协议的 armed 钉此前只落在 oracle_protocol
    # （fast-gate/discovery 腿），CI 池禁 mount-ns 时经裸 skipTest 静默
    # 跳过——armed CI 腿对本协议仍零引用，回注 --preserve-fds 类缺陷依旧
    # 全绿上市。本镜像钉把同一端到端探针接进 armed 腿：诚实模块的盐绑定
    # 判定行必须穿过真实挂载命名空间送达父端恰一门。夹具与
    # test_prompt_eval_oracle_protocol 的 GOOD_MERGE / 可见测试探针同源
    # （镜像而非跨测试模块导入：package 装载与 discover 装载两种方式下
    # 兄弟测试模块的可见性不同，镜像可保持两种入口等价）。
    @require_isolation
    def test_honest_completion_marker_survives_real_namespace_armed_leg(self):
        import sys
        with patch.dict(sys.modules, {"prompt_eval_sandbox": sandbox}):
            cases = load("armed_leg_community_cases", "prompt_eval_community_cases.py")
        good_merge = ("def merge_config(defaults, overrides):\n"
                      "    import copy\n"
                      "    out = copy.deepcopy(defaults)\n"
                      "    for key, value in overrides.items():\n"
                      "        if key in out and isinstance(out[key], dict) and isinstance(value, dict):\n"
                      "            out[key] = merge_config(out[key], value)\n"
                      "        else:\n"
                      "            out[key] = copy.deepcopy(value)\n"
                      "    return out\n")
        with tempfile.TemporaryDirectory() as directory:
            primary = Path(directory) / "primary"
            primary.mkdir()
            (primary / "config_merge.py").write_text(good_merge)
            (primary / "test_sample.py").write_text(
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(1 + 1, 2)\n\n"
                "    def test_b(self):\n        self.assertTrue('x' in 'xyz')\n")
            stub = type("L", (), {"project_snapshot": staticmethod(lambda r: {}),
                                  "no_extra_files": staticmethod(lambda b, a: True),
                                  "presented": staticmethod(lambda *a, **k: True)})()
            original = cases.subprocess
            cases.subprocess = sandbox.VerifierSubprocess
            try:
                checks = cases.grade("hidden_code", 0, Path(directory), Path(directory) / "home",
                                     {"status": "completed"}, {}, {}, [], stub, stub)[0]
            finally:
                cases.subprocess = original
        self.assertTrue(checks["visible_tests_pass"],
                        "salt-bound marker must survive the real namespace (armed leg)")
        self.assertTrue(checks["hidden_functional_and_aliasing_tests"])

    # Opt-in 之外还要求运行环境真正支持非特权挂载命名空间：本地受限环境与
    # 隔离不可用的 CI 一致——按 require_isolation 显式跳过并发出响亮告警
    # （CI 上为 ::warning:: 注解），不做静默放行。
    @require_isolation
    def test_real_namespace_hides_controller_neighbors_and_user_state(self):
        sandbox.self_test()

    # Opt-in 之外还要求运行环境真正支持非特权挂载命名空间：本地受限环境与
    # 隔离不可用的 CI 一致——按 require_isolation 显式跳过并发出响亮告警
    # （CI 上为 ::warning:: 注解），不做静默放行。
    @require_isolation
    def test_generated_code_cannot_write_its_project_during_verification(self):
        import sys
        with tempfile.TemporaryDirectory() as directory:
            project = Path(directory)
            result = sandbox.VerifierSubprocess.run([sys.executable, "-c",
                "from pathlib import Path; Path('forbidden.txt').write_text('bad')"],
                cwd=project, capture_output=True, timeout=10)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((project / "forbidden.txt").exists())


    # 端到端纯度验收：控制器环境注入 canary 后，沙箱内 PID1 的 environ
    # （同 uid 可读，正是上轮 P1 泄漏通道）必须不含 canary——把 mock 层
    # 净化钉升级为真实 /proc/1/environ 证据。armed CI 腿经
    # PINVOU_EVAL_NS_ENV_CANARY 注入 canary；本地 opt-in 无 canary 时
    # 仍验证 PID1 环境可读且仅含白名单口径。
    @require_isolation
    def test_pid1_environ_never_carries_controller_canary(self):
        canary = os.environ.get("PINVOU_EVAL_NS_ENV_CANARY")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "trial"
            (root / "primary").mkdir(parents=True)
            (root / "home").mkdir(parents=True)
            req = root / "request.json"
            req.write_text(json.dumps({"workspace_roots": [f"{sandbox.VISIBLE_ROOT}/primary"]}))
            program = (
                "from pathlib import Path\n"
                "entries = Path('/proc/1/environ').read_bytes().split(b'\\0')\n"
                "names = sorted({e.split(b'=', 1)[0].decode('utf-8', 'replace') for e in entries if e})\n"
                "print('PID1_KEYS:' + ','.join(names))\n"
            )
            result = sandbox.run_isolated(
                sandbox.command(Path("/usr/bin/true"), req, root, root / "home",
                                ["/usr/bin/python3", "-c", program]),
                capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, 0, result.stderr[:400])
            line = next(l for l in result.stdout.splitlines() if l.startswith("PID1_KEYS:"))
            names = set(line[len("PID1_KEYS:"):].split(","))
            self.assertIn("PATH", names)
            self.assertNotIn("PINVOU_EVAL_NS_ENV_CANARY", names)
            # 白名单纯度升级到真实证据层：PID1 environ 仅允许 PATH（mock 层
            # 已有同一钉，这里是真实 bwrap 下的同一口径；探针实证成立）。
            self.assertLessEqual(names, {"PATH"})
            if canary is not None:
                self.assertNotIn(canary.split("=", 1)[0], names)


class IsolationGateTests(unittest.TestCase):
    """钉死两处评审收口:bwrap 宿主环境净化与 CI 隔离门禁硬失败。"""

    def test_run_isolated_forces_minimal_host_env(self):
        seen = {}
        original_run = sandbox.subprocess.run

        def capture(argv, **kwargs):
            seen["env"] = kwargs.get("env")
            return type("Result", (), {"returncode": 0, "stdout": "", "stderr": ""})()

        with patch.object(sandbox.subprocess, "run", capture):
            sandbox.run_isolated(["/usr/bin/true"], capture_output=True)
        # bwrap 以 PID 1 保留继承 env 且 /proc/1/environ 对沙箱内同 uid 可读,
        # 因此宿主环境必须是这份最小集合,绝不能透传控制器进程环境。
        self.assertEqual(dict(seen["env"]), dict(sandbox.HOST_SPAWN_ENV))
        self.assertLessEqual(set(seen["env"]), {"PATH"})
        with patch.object(sandbox.subprocess, "run", original_run):
            pass

    def test_verifier_bwrap_branch_routes_through_run_isolated(self):
        with patch.object(sandbox.subprocess, "run") as capture, \
                patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"):
            # 分流键是 argv[0] == sys.executable：字面 /usr/bin/python3 在解释器
            # 路径不同的 runner 上走无沙箱回退分支(不传 env)，钉测试必红。
            sandbox.VerifierSubprocess.run([sys.executable, "/tmp/pinvou-eval-probe.py"])
        self.assertIs(capture.call_args.kwargs.get("env"), sandbox.HOST_SPAWN_ENV)
        argv = capture.call_args.args[0]
        self.assertIn("--unshare-all", argv)
        self.assertIn("/work/project", argv)

    def test_bwrap_plumbing_stays_inside_the_sandbox_module(self):
        # bwrap argv 的构造必须只在 prompt_eval_sandbox.py（净化与探测单一事实源）。
        # 其他脚本出现 --unshare-all 即意味着新的沙箱生成点绕过了 run_isolated。
        offenders = []
        for script in sorted(Path(__file__).resolve().parents[1].glob("*.py")):
            if script.name == "prompt_eval_sandbox.py":
                continue
            if "--unshare-all" in script.read_text(encoding="utf-8"):
                offenders.append(script.name)
        self.assertEqual(offenders, [])

    def test_etc_ssl_binds_items_individually_never_the_whole_directory(self):
        # /etc/ssl 按项 ro-bind（r1 评审 S7 的默认车道钉）：整目录绑定会把
        # /etc/ssl/private（宿主私钥）一并送进沙箱。钉 argv 形状：证书项
        # 逐项出现，且不存在整个 /etc/ssl 的绑定对。
        if not Path("/etc/ssl/certs").exists():
            self.skipTest("/etc/ssl/certs unavailable on this host")
        if shutil.which("bwrap") is None:
            # r2 评审 minor：base_args() 在无 bwrap 宿主上抛 RuntimeError——
            # 该用例钉的是 argv 形状，缺 bwrap 应当 skip 而不是 error。
            # CI 车道安装 bwrap（pr-check fast-gate），车道内不受影响。
            self.skipTest("bwrap unavailable on this host")
        argv = sandbox.base_args()
        self.assertIn("--ro-bind", argv)
        self.assertIn("/etc/ssl/certs", argv)
        self.assertIn("/etc/ssl/openssl.cnf", argv)
        for index, token in enumerate(argv):
            if token == "/etc/ssl":
                self.fail("whole /etc/ssl directory must never be ro-bound "
                          f"(argv[{index}]); bind items individually so "
                          "/etc/ssl/private stays outside")
        self.assertNotIn("/etc/ssl/private", argv)

    def test_fallback_branch_fails_closed_without_trusted_marker(self):
        # 非 python argv 走回退分支必须显式 trusted_host_tool=True：缺省失败关闭，
        # 杜绝模型生成代码被静默路由进无沙箱全环境执行。
        with patch.object(sandbox.subprocess, "run") as capture:
            with self.assertRaisesRegex(RuntimeError, "trusted_host_tool=True"):
                sandbox.VerifierSubprocess.run(["bash", "-c", "echo generated"])
            capture.assert_not_called()

    def test_fallback_branch_passes_through_with_trusted_marker(self):
        with patch.object(sandbox.subprocess, "run") as capture:
            sandbox.VerifierSubprocess.run(["git", "init", "-q", "/tmp/x"], check=True,
                                           trusted_host_tool=True)
        argv = capture.call_args.args[0]
        self.assertEqual(argv, ["git", "init", "-q", "/tmp/x"])
        # 受信标记被消费，不再透传给底层 subprocess；其余 kwargs 原样保留。
        self.assertNotIn("trusted_host_tool", capture.call_args.kwargs)
        self.assertTrue(capture.call_args.kwargs.get("check"))

    def test_empty_argv_is_rejected_before_any_spawn(self):
        # 评审 P2 收口钉（round-c 修复原无 pin）：argv 投影要取 argv[-1] 判
        # .py 项目提示，空 argv 必须在任何 spawn 前响亮拒绝。
        with patch.object(sandbox.subprocess, "run") as capture:
            with self.assertRaises(ValueError):
                sandbox.VerifierSubprocess.run([])
            capture.assert_not_called()

    def test_supplemental_alias_oracle_fails_closed_on_host_errors(self):
        # 评审 P2-4 收口钉（round-c +OSError 分支原无测试驱动）：宿主类
        # 错误必须记 failed 而非 traceback 穿透；不需要真隔离（stub 边界）。
        import sys
        with patch.dict(sys.modules, {"prompt_eval_sandbox": sandbox}):
            extra = load("extra_alias", "prompt_eval_extra_alias.py")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "config_merge.py"
            path.write_text("def merge_config(a, b):\n    return dict(a)\n")
            with patch.object(extra.VerifierSubprocess, "run", side_effect=OSError("host gone")):
                self.assertFalse(extra.check(path))
            with patch.object(extra.VerifierSubprocess, "run",
                              side_effect=RuntimeError("bwrap unavailable")):
                self.assertFalse(extra.check(path))
            with patch.object(extra.VerifierSubprocess, "run",
                              side_effect=extra.VerifierSubprocess.TimeoutExpired("cmd", 10)):
                self.assertFalse(extra.check(path))

    def test_isolation_gate_loud_skips_in_ci_when_unavailable(self):
        # 2026-11-18 池实证（light-06/07/11/16/20 与 medium-05 全部禁止挂载
        # 命名空间）后，CI 不可用从硬失败改为响亮告警跳过；钉住四象限语义：
        # 未 opt-in 一律 skip；opt-in 且可用才真跑；不可用时 CI 额外产出
        # ::warning:: 注解（run summary 可见，防配置漂移被静默吞掉）。
        outcomes = {}
        annotations = {}

        @require_isolation
        def probe(_self):
            return "ran"

        for opt_in, ci, available in [(False, True, False), (True, True, False),
                                      (True, False, False), (True, True, True)]:
            env = {}
            if opt_in:
                env["PINVOU_EVAL_NS_SELFTEST"] = "1"
            if ci:
                env["GITHUB_ACTIONS"] = "true"
            stderr = io.StringIO()
            with patch.dict(os.environ, env, clear=True), \
                    patch.object(sandbox, "isolation_available", return_value=available), \
                    patch.object(sandbox, "isolation_status", return_value="unsupported"), \
                    patch("sys.stderr", stderr):
                try:
                    outcomes[(opt_in, ci, available)] = probe(None)
                except unittest.SkipTest as skip:
                    outcomes[(opt_in, ci, available)] = f"skip:{skip}"
                except AssertionError as failure:
                    outcomes[(opt_in, ci, available)] = f"fail:{failure}"
                annotations[(opt_in, ci, available)] = stderr.getvalue()
        self.assertTrue(outcomes[(False, True, False)].startswith("skip:"))
        self.assertTrue(outcomes[(True, True, False)].startswith("skip:"))
        self.assertTrue(outcomes[(True, False, False)].startswith("skip:"))
        self.assertEqual(outcomes[(True, True, True)], "ran")
        self.assertIn("::warning::", annotations[(True, True, False)])
        self.assertNotIn("::warning::", annotations[(True, False, False)])
        self.assertNotIn("::warning::", annotations[(False, True, False)])

    def test_probe_startup_failure_is_its_own_loud_classification(self):
        # round-i 评审：探测启动失败（OSError/超时）此前与「环境不支持」同归
        # False，静默跳过会吞掉探测基础设施故障。钉三态：status=probe_failed
        # 独立存在；require_isolation 走 ::error:: 注解且 skip 理由携带
        # probe-failed 分类；与「确认不支持」的 ::warning:: 路径互斥。
        seen = {}

        @require_isolation
        def probe(_self):
            return "ran"

        for side_effect, expected in [(OSError("bwrap spawn lost"), "probe_failed"),
                                      (sandbox.subprocess.TimeoutExpired("bwrap", 15), "probe_failed")]:
            sandbox.isolation_status.cache_clear()
            sandbox.isolation_available.cache_clear()
            with patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"), \
                    patch.object(sandbox, "run_isolated", side_effect=side_effect):
                seen[expected] = sandbox.isolation_status()
            self.assertEqual(seen[expected], expected)
        # 关键词命中的“确认不支持”与“其余失败 fail-closed 判可用”口径不变。
        sandbox.isolation_status.cache_clear()
        sandbox.isolation_available.cache_clear()
        with patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"), \
                patch.object(sandbox, "run_isolated", return_value=type("R", (), {
                    "returncode": 1, "stderr": "operation not permitted"})()):
            self.assertEqual(sandbox.isolation_status(), "unsupported")
        sandbox.isolation_status.cache_clear()
        sandbox.isolation_available.cache_clear()
        with patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"), \
                patch.object(sandbox, "run_isolated", return_value=type("R", (), {
                    "returncode": 1, "stderr": "segfault at 0"})()):
            self.assertEqual(sandbox.isolation_status(), "available")
        # 布尔兼容口径：只有 available 为 True。
        self.assertTrue(sandbox.isolation_available())
        sandbox.isolation_status.cache_clear()
        sandbox.isolation_available.cache_clear()
        with patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"), \
                patch.object(sandbox, "run_isolated", side_effect=OSError("gone")):
            self.assertFalse(sandbox.isolation_available())
        # require_isolation 三态输出：probe_failed 走 ::error::，skip 理由携带分类。
        env = {"PINVOU_EVAL_NS_SELFTEST": "1", "GITHUB_ACTIONS": "true"}
        stderr = io.StringIO()
        sandbox.isolation_status.cache_clear()
        sandbox.isolation_available.cache_clear()
        with patch.dict(os.environ, env, clear=True), \
                patch.object(sandbox.shutil, "which", return_value="/usr/bin/bwrap"), \
                patch.object(sandbox, "run_isolated", side_effect=OSError("gone")), \
                patch("sys.stderr", stderr):
            try:
                outcome = probe(None)
            except unittest.SkipTest as skip:
                outcome = f"skip:{skip}"
        self.assertTrue(outcome.startswith("skip:"))
        self.assertIn("probe-failed", outcome)
        self.assertIn("::error::", stderr.getvalue())
        self.assertNotIn("::warning::", stderr.getvalue())
        # 清理缓存，避免污染同进程后续真实探测（如 armed 真隔离腿）。
        sandbox.isolation_status.cache_clear()
        sandbox.isolation_available.cache_clear()


class ProxyContractTests(unittest.TestCase):
    def test_client_cancellation_closes_streaming_upstream(self):
        cancelled = threading.Event()

        class Upstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                self.wfile.write(b"data: hello\n\n")
                self.wfile.flush()
                readable, _, _ = select.select([self.connection], [], [], 3)
                if readable and self.connection.recv(1) == b"":
                    cancelled.set()

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory)
                (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                    {"id": "fixture", "model": "fixture-model", "base_url": f"http://127.0.0.1:{upstream.server_port}/v1"}]}}))
                with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                    proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture")
                try:
                    connection = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=4)
                    connection.request("POST", "/v1/chat/completions", b"{}", {
                        "Authorization": "Bearer " + proxy.settings["advanced"]["saved_models"][0]["api_key"]})
                    response = connection.getresponse()
                    self.assertEqual(response.read(1), b"d")
                    response.close()
                    connection.close()
                    self.assertTrue(cancelled.wait(2), "upstream generation must not survive a cancelled trial")
                finally:
                    proxy.close()
        finally:
            upstream.shutdown()
            upstream.server_close()

    def test_upstream_death_before_response_returns_clean_502(self):
        # 评审 P2：RemoteDisconnected 兼具 ConnectionResetError 与
        # HTTPException 双重身份，曾被通用 ConnectionResetError 分支裸
        # return 吞掉——上游在响应开始前死亡（进程重启/LB 空闲断开的最
        # 常见形态）必须交付干净的头部前 502，而非让沙箱内 agent 挂到
        # 自身超时。
        class DyingUpstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.close_connection = True
                self.connection.close()

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), DyingUpstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory)
                (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                    {"id": "fixture", "model": "fixture-model", "base_url": f"http://127.0.0.1:{upstream.server_port}/v1"}]}}))
                with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                    proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture")
                try:
                    connection = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=4)
                    connection.request("POST", "/v1/chat/completions", b"{}", {
                        "Authorization": "Bearer " + proxy.settings["advanced"]["saved_models"][0]["api_key"]})
                    response = connection.getresponse()
                    self.assertEqual(response.status, 502,
                                     "upstream death before response must surface as 502")
                    response.read()
                finally:
                    proxy.close()
                    connection.close()
        finally:
            upstream.shutdown()
            upstream.server_close()

    def test_midstream_upstream_disconnect_fails_loudly_not_silently(self):
        # round-e 复审 P3：流中上游死亡（chunked 中途断连）必须响亮失败而非
        # 静默挂到沙箱内 agent 自身超时。补写行为与 pre-response 502 分开
        # 钉住：客户端先读到真实字节，随后读取以异常终止且不得拖满超时。
        import time as _time

        class DyingMidStreamUpstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                self.wfile.write(b"data: partial\n\n")
                self.wfile.flush()
                self.close_connection = True
                self.connection.close()

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), DyingMidStreamUpstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory)
                (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                    {"id": "fixture", "model": "fixture-model", "base_url": f"http://127.0.0.1:{upstream.server_port}/v1"}]}}))
                with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                    proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture")
                try:
                    started = _time.monotonic()
                    connection = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=4)
                    connection.request("POST", "/v1/chat/completions", b"{}", {
                        "Authorization": "Bearer " + proxy.settings["advanced"]["saved_models"][0]["api_key"]})
                    response = connection.getresponse()
                    self.assertEqual(response.status, 200)
                    # 补写的 502 行在客户端是畸形块：读取（首次或后续）必须以
                    # 异常响亮终止，而非静默挂到沙箱内 agent 自身超时。
                    with self.assertRaises((http.client.HTTPException, ConnectionError, OSError, ValueError)):
                        response.read(1)
                        response.read()
                    self.assertLess(_time.monotonic() - started, 3.5,
                                    "mid-stream death must fail loudly, not hang until timeout")
                finally:
                    proxy.close()
                    connection.close()
        finally:
            upstream.shutdown()
            upstream.server_close()

    def test_forwarding_preserves_body_and_keeps_real_auth_out_of_agent_settings(self):
        observed = {}

        class Upstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                observed["auth"] = self.headers.get("Authorization")
                observed["headers"] = {k.lower(): v for k, v in self.headers.items()}
                observed["body"] = self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"result":"from-upstream"}')

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory)
                config = {"advanced": {"saved_models": [{"id": "fixture", "model": "fixture-model",
                           "base_url": f"http://127.0.0.1:{upstream.server_port}/v1",
                           "vendor": "glm", "credential_ref": {"service": "fixture", "account": "fixture"}}]}}
                (home / "settings.json").write_text(json.dumps(config))
                with patch.object(proxy_module, "resolve_key", return_value="synthetic-unit-credential"):
                    proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture")
                try:
                    selected = proxy.settings["advanced"]["saved_models"][0]
                    self.assertNotIn("credential_ref", selected)
                    self.assertNotIn("synthetic-unit-credential", json.dumps(proxy.settings))
                    self.assertEqual(selected["vendor"], "glm")
                    body = b'{"model":"fixture-model","messages":[{"role":"user","content":"hello"}],"stream":false}'
                    request = Request(selected["base_url"] + "/chat/completions", data=body,
                                      headers={"Authorization": "Bearer " + selected["api_key"], "Content-Type": "application/json",
                                               "Cookie": "synthetic-cookie", "X-Api-Key": "synthetic-other-key",
                                               "Proxy-Authorization": "synthetic-proxy-key", "Anthropic-Version": "2023-06-01"})
                    with urlopen(request, timeout=5) as response:
                        self.assertEqual(response.read(), b'{"result":"from-upstream"}')
                    self.assertEqual(observed["body"], body)
                    self.assertEqual(observed["auth"], "Bearer synthetic-unit-credential")
                    for secret_header in ["cookie", "x-api-key", "proxy-authorization"]:
                        self.assertNotIn(secret_header, observed["headers"])
                    self.assertEqual(observed["headers"]["anthropic-version"], "2023-06-01")
                    self.assertNotIn("messages", proxy.wire_shapes[0]["parameters"])
                finally:
                    proxy.close()
        finally:
            upstream.shutdown()
            upstream.server_close()

    def test_malformed_body_and_non_ascii_auth_get_clean_responses(self):
        """合法 JSON 非对象体与非 ASCII Authorization 必须得到干净 HTTP 响应。

        两条客户端可控输入曾让处理线程裸崩（AttributeError/TypeError）：
        连接被硬断（RemoteDisconnected）而非 4xx，控制器 stderr 刷 traceback
        （round-h 评审 P3）。判别形态：断言收到结构化状态码——处理线程崩溃
        时 http.client 只会抛 RemoteDisconnected，本测试即红。
        """
        class Upstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"result":"from-upstream"}')

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory)
                (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                    {"id": "fixture", "model": "fixture-model", "base_url": f"http://127.0.0.1:{upstream.server_port}/v1"}]}}))
                with patch.object(proxy_module, "resolve_key", return_value="synthetic-unit-credential"):
                    proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture")
                try:
                    capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
                    # 合法 JSON 非对象体：不记录 wire shape、照常转发。
                    connection = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=4)
                    connection.request("POST", "/v1/chat/completions", b"[1,2]",
                                       {"Authorization": "Bearer " + capability})
                    with connection.getresponse() as response:
                        self.assertEqual(response.status, 200)
                    connection.close()
                    self.assertEqual(proxy.wire_shapes, [])
                    connection = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=4)
                    connection.request("POST", "/v1/chat/completions", b"42",
                                       {"Authorization": "Bearer " + capability})
                    with connection.getresponse() as response:
                        self.assertEqual(response.status, 200)
                    connection.close()
                    self.assertEqual(proxy.wire_shapes, [])
                    # 非 ASCII Authorization：不匹配即干净 403，绝不 TypeError 裸崩。
                    connection = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=4)
                    connection.request("POST", "/v1/chat/completions", b"{}", {"Authorization": "Bearer caf\xe9"})
                    with connection.getresponse() as response:
                        self.assertEqual(response.status, 403)
                    connection.close()
                finally:
                    proxy.close()
        finally:
            upstream.shutdown()
            upstream.server_close()


class ProxyBoundsTests(unittest.TestCase):
    def _proxy(self, base_url="http://127.0.0.1:9/v1"):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model", "base_url": base_url}]}}))
            with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                return proxy_module.ModelProxy(Path("unused"), home, "fixture")

    def _raw_exchange(self, proxy, headers, body=b"", shutdown_write=False, timeout=3):
        capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
        lines = ["POST /v1/chat/completions HTTP/1.1", "Host: 127.0.0.1",
                 f"Authorization: Bearer {capability}"]
        if headers:
            lines.extend(headers.split("\r\n"))
        head = ("\r\n".join(lines) + "\r\n\r\n").encode("ascii")
        with socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=timeout) as sock:
            sock.sendall(head + body)
            if shutdown_write:
                sock.shutdown(socket.SHUT_WR)
            sock.settimeout(timeout)
            chunks = []
            while True:
                try:
                    chunk = sock.recv(4096)
                except socket.timeout:
                    break
                if not chunk:
                    break
                chunks.append(chunk)
            return b"".join(chunks)

    def test_content_length_is_strict_and_rejects_framing_ambiguity(self):
        proxy = self._proxy()
        try:
            for headers in (
                "Content-Length: +5",
                "Content-Length: 5 ",
                "Content-Length: 1_0",
                "Content-Length: -1",
                "Content-Length: abc",
                "",
                "Content-Length: 2\r\nContent-Length: 2",
                "Content-Length: 2\r\nContent-Length: 3",
                "Transfer-Encoding: chunked",
                "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
                "Transfer-Encoding: chunked\r\nContent-Length: 2",
            ):
                with self.subTest(headers=headers):
                    response = self._raw_exchange(proxy, headers)
                    self.assertTrue(response.startswith(b"HTTP/1.1 400 "),
                                    response.split(b"\r\n", 1)[0])
        finally:
            proxy.close()

    def test_negative_and_oversized_lengths_and_short_body_are_rejected(self):
        proxy = self._proxy()
        try:
            response = self._raw_exchange(
                proxy, f"Content-Length: {proxy_module.MAX_PROXY_BODY_BYTES + 1}")
            self.assertTrue(response.startswith(b"HTTP/1.1 413 "),
                            response.split(b"\r\n", 1)[0])
            # Client half-closes after fewer bytes than declared: never treat
            # the truncated body as a short request body.
            response = self._raw_exchange(proxy, "Content-Length: 5", body=b"ab",
                                          shutdown_write=True)
            self.assertTrue(response.startswith(b"HTTP/1.1 400 "),
                            response.split(b"\r\n", 1)[0])
        finally:
            proxy.close()

    def test_incomplete_body_times_out_cleanly(self):
        with patch.object(proxy_module, "HANDLER_TIMEOUT_SECONDS", 0.2):
            proxy = self._proxy()
        try:
            started = __import__("time").monotonic()
            response = self._raw_exchange(proxy, "Content-Length: 5", timeout=3)
            self.assertTrue(response.startswith(b"HTTP/1.1 408 "),
                            response.split(b"\r\n", 1)[0])
            self.assertLess(__import__("time").monotonic() - started, 2.0)
        finally:
            proxy.close()

    def test_wire_shapes_serialized_bytes_and_count_are_bounded(self):
        proxy = self._proxy()
        try:
            for index in range(proxy_module.MAX_WIRE_SHAPES + 16):
                proxy.record_wire_shape("/v1/chat/completions",
                                        {"model": "fixture-model", "temperature": index})
            self.assertTrue(proxy.wire_shapes_truncated)
            self.assertLessEqual(len(proxy.wire_shapes), proxy_module.MAX_WIRE_SHAPES)
            self.assertTrue(any(entry.get("truncated") is True for entry in proxy.wire_shapes))
            serialized = json.dumps(proxy.wire_shapes, ensure_ascii=False).encode("utf-8")
            self.assertLessEqual(len(serialized), proxy_module.MAX_WIRE_SHAPES_BYTES + 4096)

            proxy2 = self._proxy()
            try:
                huge = "x" * (proxy_module.MAX_WIRE_SHAPES_BYTES + 1)
                proxy2.record_wire_shape("/v1/chat/completions",
                                         {"model": "fixture-model",
                                          "chat_template_kwargs": {"data": huge}})
                self.assertTrue(proxy2.wire_shapes_truncated)
                self.assertLess(len(json.dumps(proxy2.wire_shapes)), 4096)
            finally:
                proxy2.close()
        finally:
            proxy.close()

    def test_wire_shape_appends_are_thread_safe(self):
        proxy = self._proxy()
        try:
            threads = [threading.Thread(
                target=lambda base=base: [proxy.record_wire_shape(
                    "/v1/chat/completions", {"model": "fixture-model", "temperature": i})
                    for i in range(base, base + 50)]) for base in range(0, 400, 50)]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
            self.assertLessEqual(len(proxy.wire_shapes), proxy_module.MAX_WIRE_SHAPES)
            self.assertTrue(proxy.wire_shapes_truncated)
        finally:
            proxy.close()

    def test_drip_feed_body_hits_total_deadline_and_releases_slot(self):
        with patch.object(proxy_module, "BODY_READ_DEADLINE_SECONDS", 0.3):
            proxy = self._proxy()
            try:
                capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
                head = (f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                        f"Authorization: Bearer {capability}\r\nContent-Length: 1000\r\n"
                        f"Connection: close\r\n\r\n").encode()
                started = time.monotonic()
                received = b""
                with socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=2) as sock:
                    sock.settimeout(2)
                    sock.sendall(head)
                    stop = threading.Event()

                    def drip():
                        while not stop.is_set():
                            try:
                                sock.sendall(b"x")
                            except OSError:
                                return
                            stop.wait(0.03)

                    worker = threading.Thread(target=drip, daemon=True)
                    worker.start()
                    deadline_elapsed = None
                    try:
                        while True:
                            chunk = sock.recv(4096)
                            if deadline_elapsed is None:
                                deadline_elapsed = time.monotonic() - started
                            if not chunk:
                                break
                            received += chunk
                    except OSError:
                        if deadline_elapsed is None:
                            deadline_elapsed = time.monotonic() - started
                    finally:
                        stop.set()
                        worker.join(timeout=1)
                self.assertTrue(received.startswith(b"HTTP/1.1 408 "), received[:120])
                self.assertIsNotNone(deadline_elapsed)
                self.assertLess(deadline_elapsed, 1.0,
                                "408 must arrive at the wall-clock deadline while drip is still active")
                self.assertGreaterEqual(deadline_elapsed, 0.2)
                acquired = proxy.server._handler_slots.acquire(blocking=False)
                self.assertTrue(acquired, "body deadline must release the handler slot")
                if acquired:
                    proxy.server._handler_slots.release()
            finally:
                proxy.close()

    def test_keepalive_connection_survives_idle_beyond_body_chunk_timeout(self):
        class Upstream(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                payload = b'{"ok": true}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        try:
            with patch.object(proxy_module, "HANDLER_TIMEOUT_SECONDS", 0.2):
                proxy = self._proxy(f"http://127.0.0.1:{upstream.server_port}/v1")
            self.assertGreaterEqual(proxy_module.IDLE_KEEPALIVE_TIMEOUT_SECONDS, 120)
            try:
                capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
                connection = http.client.HTTPConnection(
                    "127.0.0.1", proxy.server.server_port, timeout=5)
                try:
                    statuses = []
                    for _ in range(2):
                        connection.request("POST", "/v1/chat/completions", b"{}",
                                           {"Authorization": "Bearer " + capability})
                        with connection.getresponse() as response:
                            statuses.append(response.status)
                            response.read()
                        time.sleep(0.6)
                    self.assertEqual(statuses, [200, 200])
                finally:
                    connection.close()
            finally:
                proxy.close()
        finally:
            upstream.shutdown()
            upstream.server_close()

    def test_header_slowloris_wall_clock_deadline_releases_slots(self):
        proxy = None
        socks = []
        stop = threading.Event()
        try:
            with patch.object(proxy_module, "MAX_PROXY_CONCURRENCY", 4), \
                    patch.object(proxy_module, "HEADER_READ_DEADLINE_SECONDS", 0.6):
                proxy = self._proxy()
            # All four sockets stall mid-header-line (no newline at all), so a
            # per-recv socket timeout alone would never fire.
            with patch.object(proxy_module, "HEADER_READ_DEADLINE_SECONDS", 0.6):
                socks = [socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=2)
                         for _ in range(4)]
                for sock in socks:
                    sock.sendall(b"POST /v1/chat/completions HTTP/1.1\r\nX-Drip: ")

                def drip(sock):
                    while not stop.is_set():
                        try:
                            sock.sendall(b"a")
                        except OSError:
                            return
                        stop.wait(0.02)

                workers = [threading.Thread(target=drip, args=(sock,), daemon=True)
                           for sock in socks]
                started = time.monotonic()
                for worker in workers:
                    worker.start()
                # Drain each socket until EOF/reset, bounded well below a stall.
                for sock in socks:
                    sock.settimeout(4.0)
                    try:
                        while sock.recv(4096):
                            pass
                    except OSError:
                        pass
            elapsed = time.monotonic() - started
            self.assertLess(elapsed, 3.0,
                            f"header slowloris held handler slots past wall-clock deadline ({elapsed:.2f}s)")
            stop.set()
            for worker in workers:
                worker.join(timeout=1)
            for sock in socks:
                sock.close()
            socks = []
            # Handler threads release their slot in a finally block that can
            # land just after the client sockets close; poll briefly instead
            # of racing the teardown (observed ~2.4% flake under load).
            deadline = time.monotonic() + 2.0
            acquired = 0
            while time.monotonic() < deadline:
                acquired = 0
                try:
                    while proxy.server._handler_slots.acquire(blocking=False):
                        acquired += 1
                finally:
                    for _ in range(acquired):
                        proxy.server._handler_slots.release()
                if acquired == 4:
                    break
                time.sleep(0.02)
            self.assertEqual(acquired, 4, "all handler slots must be freed after header deadline")
            # A fresh legitimate request gets a clean response, never 503.
            response = self._raw_exchange(proxy, "Content-Length: 0", timeout=3)
            self.assertTrue(response.startswith(b"HTTP/1.1 502 "), response[:120])
        finally:
            stop.set()
            for sock in socks:
                sock.close()
            if proxy is not None:
                proxy.close()

    def test_upstream_key_stripped_and_invalid_keys_rejected_before_serving(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model", "base_url": "http://127.0.0.1:9/v1"}]}}))
            sock_path = home / "proxy.sock"
            with patch.object(proxy_module, "resolve_key", return_value="  unit-only-credential \n"):
                proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture", socket_path=sock_path)
            try:
                self.assertEqual(proxy._key, "unit-only-credential")
            finally:
                proxy.close()

            for bad in ("sk-canary-9988\nInjected: 1", "sk-canary-9988\r\nX: 1",
                        "sk-canary-\u4f60\u597d", "sk-canary\x00", "   ", 123):
                with self.subTest(bad=type(bad).__name__):
                    with patch.object(proxy_module, "resolve_key", return_value=bad):
                        with self.assertRaises((ValueError, RuntimeError)) as caught:
                            proxy_module.ModelProxy(Path("unused"), home, "fixture",
                                                    socket_path=sock_path)
                    self.assertNotIn("canary", str(caught.exception))
                    self.assertFalse(sock_path.exists(),
                                     "invalid key must be rejected before server socket creation")

    def test_value_error_from_upstream_open_returns_clean_502_without_key_leak(self):
        class FailingOpener:
            def open(self, *_args, **_kwargs):
                raise ValueError("Invalid header value b'Bearer canary-secret-key-777\\n'")

        proxy = None
        stderr_sink = io.StringIO()
        try:
            with patch.object(proxy_module, "resolve_key", return_value="canary-secret-key-777"):
                proxy = self._proxy()
            proxy._key = "canary-secret-key-777"
            with patch.object(proxy_module, "build_opener", return_value=FailingOpener()), \
                    contextlib.redirect_stderr(stderr_sink):
                capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
                connection = http.client.HTTPConnection(
                    "127.0.0.1", proxy.server.server_port, timeout=5)
                try:
                    connection.request("POST", "/v1/chat/completions", b"{}",
                                       {"Authorization": "Bearer " + capability})
                    with connection.getresponse() as response:
                        self.assertEqual(response.status, 502)
                        body = response.read()
                        self.assertNotIn(b"canary-secret-key-777", body)
                finally:
                    connection.close()
            self.assertNotIn("canary-secret-key-777", stderr_sink.getvalue())
            self.assertNotIn("Traceback", stderr_sink.getvalue())
        finally:
            if proxy is not None:
                proxy.close()

    def test_get_with_body_and_forbidden_requests_close_connection_cleanly(self):
        class Upstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                payload = b"ok"
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        proxy = self._proxy(f"http://127.0.0.1:{upstream.server_port}/v1")
        try:
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            with socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=3) as sock:
                sock.settimeout(3)
                sock.sendall((f"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                              f"Authorization: Bearer {capability}\r\nContent-Length: 4\r\n"
                              f"Connection: keep-alive\r\n\r\ntest").encode())
                data = b""
                while True:
                    chunk = sock.recv(4096)
                    if not chunk:
                        break
                    data += chunk
                self.assertTrue(data.startswith(b"HTTP/1.1 400 "), data[:80])
            with socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=3) as sock:
                sock.settimeout(3)
                sock.sendall(b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                             b"Authorization: Bearer wrong\r\n\r\n")
                data = b""
                while True:
                    chunk = sock.recv(4096)
                    if not chunk:
                        break
                    data += chunk
                self.assertTrue(data.startswith(b"HTTP/1.1 403 "), data[:80])
            with socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=3) as sock:
                sock.settimeout(3)
                sock.sendall((f"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                              f"Authorization: Bearer {capability}\r\n\r\n").encode())
                response = http.client.HTTPResponse(sock)
                response.begin()
                self.assertEqual(response.status, 200)
                response.read()
        finally:
            proxy.close()
            upstream.shutdown()
            upstream.server_close()

    def test_large_body_skips_wire_shape_recording_but_forwards(self):
        observed = {}

        class Upstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                observed["body"] = self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        proxy = self._proxy(f"http://127.0.0.1:{upstream.server_port}/v1")
        try:
            body = json.dumps({
                "model": "fixture-model",
                "chat_template_kwargs": {"blob": "x" * (proxy_module.MAX_WIRE_SHAPES_BYTES + 1024)},
            }).encode()
            response = self._raw_exchange(
                proxy, f"Content-Length: {len(body)}\r\nConnection: close", body=body, timeout=5)
            self.assertTrue(response.startswith(b"HTTP/1.1 200 "), response[:120])
            self.assertEqual(observed.get("body"), body)
            self.assertEqual(proxy.wire_shapes, [])
            self.assertFalse(proxy.wire_shapes_truncated)
        finally:
            proxy.close()
            upstream.shutdown()
            upstream.server_close()

    def test_scrub_is_case_and_separator_insensitive_for_credentials(self):
        scrubbed = proxy_module.scrub({
            "X-Api-Key": "s", "authorization": "a", "Authorization": "A",
            "ApiKey": "k", "apiKey": "k2", "client_secret": "cs",
            "credential_ref": {"service": "s"}, "ok": 1,
            "nested": [{"Refresh_Token": "rt"}],
        })
        for key in ("X-Api-Key", "authorization", "Authorization", "ApiKey", "apiKey", "client_secret"):
            self.assertEqual(scrubbed[key], "", key)
        self.assertNotIn("credential_ref", scrubbed)
        self.assertEqual(scrubbed["ok"], 1)
        self.assertEqual(scrubbed["nested"][0]["Refresh_Token"], "")

    def test_concurrent_handler_slots_are_bounded(self):
        entered = threading.Event()
        release = threading.Event()

        class SlowUpstream(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                entered.set()
                release.wait(5)
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), SlowUpstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        proxy = None
        try:
            with patch.object(proxy_module, "MAX_PROXY_CONCURRENCY", 1), \
                    patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                with tempfile.TemporaryDirectory() as directory:
                    home = Path(directory)
                    (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                        {"id": "fixture", "model": "fixture-model",
                         "base_url": f"http://127.0.0.1:{upstream.server_port}/v1"}]}}))
                    proxy = proxy_module.ModelProxy(Path("unused"), home, "fixture")
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            request = (f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                       f"Authorization: Bearer {capability}\r\nContent-Length: 2\r\n"
                       f"Connection: close\r\n\r\n{{}}").encode()
            first = socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=3)
            try:
                first.sendall(request)
                self.assertTrue(entered.wait(2), "first request must occupy the slot")
                response = self._raw_exchange(
                    proxy, "Content-Length: 2", body=b"{}", timeout=2)
                self.assertTrue(response.startswith(b"HTTP/1.1 503 "),
                                response.split(b"\r\n", 1)[0])
                release.set()
                first.settimeout(3)
                data = b""
                while b"\r\n" not in data:
                    chunk = first.recv(1024)
                    if not chunk:
                        break
                    data += chunk
                self.assertTrue(data.startswith(b"HTTP/1.1 200 "), data[:80])
            finally:
                release.set()
                first.close()
        finally:
            if proxy is not None:
                proxy.close()
            upstream.shutdown()
            upstream.server_close()


class SandboxCommandEncodingTests(unittest.TestCase):
    """请求文件读取端 UTF-8 钉（round-h 评审 P3）。

    请求文件由驱动以 ensure_ascii=False 写入中文提示词；裸 read_text 在
    C locale 下对合法内容即 UnicodeDecodeError。判别形态：钉缺席时本测试
    在 C locale 下必红。POSIX 限定（Windows ANSI 代码页语义不同）。
    """

    def test_request_file_with_chinese_prompt_reads_identically_in_c_locale(self):
        if os.name != "posix":
            self.skipTest("locale pinning is POSIX-specific")
        if shutil.which("bwrap") is None:
            # 本钉验证的是 command() 读取端的 C-locale 行为，而 command()
            # 在无 bwrap 宿主上按设计抛 RuntimeError（round-5 评审 minor 6：
            # 此前缺这道门，darwin 本地套件被误报为红）。
            self.skipTest("bubblewrap unavailable on this host")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "home").mkdir()
            request = root / "request.json"
            request.write_text(json.dumps({"workspace": "/work/trial/primary",
                                           "prompts": ["第一轮中文提示"]}, ensure_ascii=False),
                               encoding="utf-8")
            # 子进程源码保持纯 ASCII：C locale 下 -c argv 按本地编码解码，中文
            # 字面量过不了命令行本身；中文内容只经请求文件（utf-8 落盘）传递，
            # 解码正确性由 command() 的读取端钉验证。
            code = ("import json, sys\n"
                    "from pathlib import Path\n"
                    "sys.path.insert(0, {scripts!r})\n"
                    "import importlib.util\n"
                    "spec = importlib.util.spec_from_file_location('sbx', {sandbox!r})\n"
                    "sbx = importlib.util.module_from_spec(spec); spec.loader.exec_module(sbx)\n"
                    "args = sbx.command(Path({agent!r}), Path({request!r}), Path({root!r}), Path({home!r}),"
                    " proxy_socket=Path({sock!r}), xvfb=Path({xvfb!r}))\n"
                    "print('OK')\n").format(scripts=str(SCRIPTS), sandbox=str(SCRIPTS / "prompt_eval_sandbox.py"),
                                            agent=str(root / "agent-stub"), request=str(request),
                                            root=str(root), home=str(root / "home"),
                                            sock=str(root / "proxy.sock"), xvfb=str(root / "xvfb"))
            env = dict(os.environ, LC_ALL="C", LANG="C",
                       PYTHONCOERCECLOCALE="0", PYTHONUTF8="0")
            # 不得加 -I：它隐含 -E，忽略 PYTHONUTF8/PYTHONCOERCECLOCALE，钉缺席时
            # 本测试在 C locale 下被 UTF-8 模式洗绿（变异验证教训）；cwd 指向临时
            # 目录避免 -c 模式下工作目录入 sys.path 的影子模块。
            result = subprocess.run([sys.executable, "-c", code],
                                    capture_output=True, env=env, timeout=60, cwd=str(root))
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            self.assertIn(b"OK", result.stdout)


if __name__ == "__main__":
    unittest.main()
