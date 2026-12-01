"""Unit pins for the in-namespace display/relay bootstrap startup sequence."""

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parents[1] / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


bootstrap = load("prompt_eval_namespace_bootstrap", "prompt_eval_namespace_bootstrap.py")

DISPLAY = "/opt/pinvou-eval/Xvfb"
RELAY = "/usr/bin/socat"
AGENT = "/opt/pinvou-eval/agent"


class FakeSocket:
    """create_connection 返回值的最小上下文管理器（源码用 with 持有连接）。"""

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        return False


class FakeChild:
    """记录 terminate/wait/kill 次序的桩子进程；poll/wait 行为按场景注入。

    wait_error 只在带 timeout 的清理等待（wait(timeout=2)）上触发：主路径的
    agent.wait() 不带 timeout，不应被清理期的超时桩误伤。
    """

    def __init__(self, record, argv, poll_value=None, wait_error=None):
        self.record = record
        self.argv = argv
        self.poll_value = poll_value
        self.wait_error = wait_error

    def poll(self):
        return self.poll_value

    def terminate(self):
        self.record.append(("terminate", self.argv[0]))

    def wait(self, timeout=None):
        self.record.append(("wait", self.argv[0]))
        if timeout is not None and self.wait_error is not None:
            raise self.wait_error
        return 0

    def kill(self):
        self.record.append(("kill", self.argv[0]))


class NamespaceBootstrapTests(unittest.TestCase):
    """round-d 评审 P2-4b 收口：bootstrap 脚本此前零覆盖。

    真实子进程边界全部替换为桩：Popen 只记录 argv/env 与回收次序，socket 只
    回答 18000 是否就绪，X99 套接字文件在临时 runtime 根里手工摆放，sleep
    折叠为计数。runtime_root 注入临时目录后，脚本不再触碰真实 /tmp。
    """

    def fake_popen(self, spawned, record, poll_values=None, wait_error=None):
        def spawn(argv, **kwargs):
            spawned.append((argv, kwargs.get("env")))
            return FakeChild(record, argv, poll_value=(poll_values or {}).get(argv[0]),
                             wait_error=wait_error)
        return spawn

    def fake_sleep_revealing_x99(self, root, sleeps):
        # 源码的 .X11-unix mkdir 不带 exist_ok，夹具不能预建该目录；改为在第一轮
        # sleep 时补上 X99 占位文件——等价于 Xvfb 异步建好套接字，首轮未就绪、
        # 次轮就绪，且 mkdir 语义保持真实路径不被打桩。
        def sleep(_seconds):
            sleeps.append(_seconds)
            (root / ".X11-unix" / "X99").touch()
        return sleep

    def test_ready_path_scopes_env_launches_agent_and_reaps_in_reverse_order(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            spawned = []
            record = []
            connections = []
            sleeps = []

            def fake_connect(address, timeout=None):
                connections.append((address, timeout))
                return FakeSocket()

            with patch.object(bootstrap.subprocess, "Popen", self.fake_popen(spawned, record)), \
                    patch.object(bootstrap.socket, "create_connection", fake_connect), \
                    patch.object(bootstrap.time, "sleep", self.fake_sleep_revealing_x99(root, sleeps)):
                rc = bootstrap.main(runtime_root=root)
            self.assertEqual(rc, 0)
            display_argv, display_env = spawned[0]
            relay_argv, relay_env = spawned[1]
            agent_argv, agent_env = spawned[2]
            self.assertEqual(display_argv, [DISPLAY, ":99", "-screen", "0", "1024x768x24",
                                            "-nolisten", "tcp", "-extension", "GLX", "-ac"])
            self.assertEqual(display_env["DISPLAY"], ":99")
            self.assertEqual(display_env["XDG_RUNTIME_DIR"], str(root / "runtime"))
            # relay 不注入 env（继承命名空间内既有环境），display 与 agent 才注入。
            self.assertIsNone(relay_env)
            self.assertEqual(relay_argv, [RELAY, "TCP-LISTEN:18000,bind=127.0.0.1,reuseaddr,fork",
                                          "UNIX-CONNECT:/run/pinvou/model.sock"])
            self.assertEqual(agent_argv, [AGENT, "/run/pinvou/request.json"])
            self.assertEqual(agent_env["DISPLAY"], ":99")
            self.assertEqual(agent_env["XDG_RUNTIME_DIR"], str(root / "runtime"))
            self.assertEqual(connections, [(("127.0.0.1", 18000), .1)])
            self.assertEqual(len(sleeps), 1)  # 次轮即就绪，不得空转跑满轮询
            # finally 回收按 spawn 逆序：agent → relay → display（terminate 记录）。
            self.assertEqual([name for action, name in record if action == "terminate"],
                             [AGENT, RELAY, DISPLAY])
            self.assertTrue((root / "runtime").exists())
            self.assertTrue((root / ".X11-unix").exists())

    def test_unready_bootstrap_fails_loud_reaps_reverse_and_keeps_runtime_dir(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            spawned = []
            record = []
            sleeps = []

            def fake_connect(address, timeout=None):
                raise OSError("relay never came up")

            with patch.object(bootstrap.subprocess, "Popen", self.fake_popen(spawned, record)), \
                    patch.object(bootstrap.socket, "create_connection", fake_connect), \
                    patch.object(bootstrap.time, "sleep", lambda _s: sleeps.append(_s)):
                with self.assertRaisesRegex(RuntimeError, "display=None relay=None"):
                    bootstrap.main(runtime_root=root)
            # X99 从未出现且 connect 持续 OSError：跑满轮询后 fail-loud，两个 poll
            # 结果都要出现在报错里（display=None relay=None 由上面的 regex 钉住）。
            self.assertEqual(len(sleeps), 100)
            # mkdir 发生在失败之前，runtime 根必须留下（隔离命名空间的可见证据）。
            self.assertTrue((root / "runtime").exists())
            self.assertTrue((root / ".X11-unix").exists())
            # 失败路径只有 display+relay 两个孩子，同样按 spawn 逆序回收。
            self.assertEqual([name for action, name in record if action == "terminate"],
                             [RELAY, DISPLAY])
            self.assertEqual([argv for argv, _env in spawned], [[DISPLAY, ":99", "-screen", "0",
                                                                 "1024x768x24", "-nolisten", "tcp",
                                                                 "-extension", "GLX", "-ac"],
                                                                [RELAY, "TCP-LISTEN:18000,bind=127.0.0.1,reuseaddr,fork",
                                                                 "UNIX-CONNECT:/run/pinvou/model.sock"]])

    def test_cleanup_wait_timeout_escalates_from_terminate_to_kill(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            spawned = []
            record = []
            expired = subprocess.TimeoutExpired(cmd="bootstrap", timeout=2)
            with patch.object(bootstrap.subprocess, "Popen",
                              self.fake_popen(spawned, record, wait_error=expired)), \
                    patch.object(bootstrap.socket, "create_connection",
                                 lambda _address, timeout=None: FakeSocket()), \
                    patch.object(bootstrap.time, "sleep", self.fake_sleep_revealing_x99(root, [])):
                rc = bootstrap.main(runtime_root=root)
            self.assertEqual(rc, 0)
            # wait(timeout=2) 超时的孩子必须被 kill 兜底；两个清理阶段都保持
            # spawn 逆序，因此每个孩子的 terminate 都先于自己的 kill。
            self.assertEqual([name for action, name in record if action in ("terminate", "kill")],
                             [AGENT, RELAY, DISPLAY, AGENT, RELAY, DISPLAY])
            # 每个孩子恰好一次 terminate + 一次 kill；agent 另有一次主等待。
            self.assertEqual(record.count(("terminate", AGENT)), 1)
            self.assertEqual(record.count(("kill", AGENT)), 1)
            self.assertEqual(record.count(("terminate", RELAY)), 1)
            self.assertEqual(record.count(("kill", RELAY)), 1)
            self.assertEqual(record.count(("terminate", DISPLAY)), 1)
            self.assertEqual(record.count(("kill", DISPLAY)), 1)

    def test_dead_display_breaks_poll_loop_without_waiting_full_cycle(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            spawned = []
            record = []
            sleeps = []

            def fake_connect(address, timeout=None):
                raise OSError("probe must not be reached once display died")

            with patch.object(bootstrap.subprocess, "Popen",
                              self.fake_popen(spawned, record, poll_values={DISPLAY: 1})), \
                    patch.object(bootstrap.socket, "create_connection", fake_connect), \
                    patch.object(bootstrap.time, "sleep", lambda _s: sleeps.append(_s)):
                with self.assertRaisesRegex(RuntimeError, "display=1 relay=None"):
                    bootstrap.main(runtime_root=root)
            # Xvfb 启动即死：首轮 poll 就该 break，绝不允许耗完 100 次轮询。
            self.assertEqual(sleeps, [])
            # 已退出的 display（poll=1）按源码 poll() is None 条件跳过 terminate，
            # 只有存活的 relay 被 terminate；display 由 wait 阶段统一收割。
            self.assertEqual([name for action, name in record if action == "terminate"], [RELAY])
            self.assertNotIn(("terminate", DISPLAY), record)
            self.assertIn(("wait", DISPLAY), record)


if __name__ == "__main__":
    unittest.main()
