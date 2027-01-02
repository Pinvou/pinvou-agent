"""Regression controls for cross-source skew, numeric boundaries and resume."""

import ast
import importlib.util
import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("oracle_suite", SCRIPTS / "eval-prompt-suite.py")
suite = importlib.util.module_from_spec(spec)
spec.loader.exec_module(suite)


class CommunityDriverGuards(unittest.TestCase):
    def test_repetitions_below_one_is_rejected_before_any_effect(self):
        import sys
        sys.path.insert(0, str(SCRIPTS))
        spec = importlib.util.spec_from_file_location(
            "eval_community", SCRIPTS / "eval-prompt-community.py")
        community = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(community)
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            args = SimpleNamespace(repetitions=0, output=output)
            with self.assertRaisesRegex(ValueError, "--repetitions must be >= 1"):
                community.run(args)
            self.assertFalse(output.exists(), "guard must fire before any artifact is written")

    def test_suite_repetitions_guard_fires_before_any_attribute_or_artifact(self):
        spec = importlib.util.spec_from_file_location(
            "eval_suite_guard", SCRIPTS / "eval-prompt-suite.py")
        suite_module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(suite_module)
        # 守卫前置后 args.output 甚至不需要存在——守卫先于一切属性访问与落盘
        with self.assertRaisesRegex(ValueError, "--repetitions must be >= 1"):
            suite_module.run(SimpleNamespace(repetitions=0))


class EvaluationOracleTests(unittest.TestCase):
    def test_presentation_uses_its_own_settled_result_despite_product_event_skew(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            home = root / "home"
            (home / "sessions").mkdir(parents=True)
            target = root / "primary/report.md"
            target.parent.mkdir()
            target.write_text("项目周报 待验收")
            (root / "case.json").write_text(json.dumps({"prompts": ["create report", "revise report"]}))
            session = home / "sessions/session.json"
            first = [
                {"role": "user", "content": [{"type": "text", "text": "create report"}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "reused",
                    "name": "mcp_pinvou3_present_artifact", "input": {"path": str(target)}}]},
            ]
            report = {"status": "Completed", "session_id": "session",
                      "tool_events": [{"name": "read", "failed": False}]}
            for failure, expected in [(True, False), (False, True), (None, False)]:
                messages = list(first)
                if failure is not None:
                    messages.append({"role": "user", "content": [{"type": "tool_result",
                        "tool_use_id": "reused", "is_error": failure}]})
                session.write_text(json.dumps({"messages": messages}))
                self.assertEqual(suite.checks_for("artifact", 0, root, home, report, "", {})["presented"], expected)
            second = [
                {"role": "user", "content": [{"type": "text", "text": "revise report"}]},
                first[1],
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "reused", "is_error": True}]},
            ]
            session.write_text(json.dumps({"messages": first + [
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "reused"}]}] + second}))
            self.assertFalse(suite.checks_for("artifact", 1, root, home, report, "", {})["presented"])
            self.assertFalse(suite.presented([{"name": "mcp_pinvou3_present_artifact", "failed": False,
                                              "input": {"path": str(target) + ".other"}}], target))

    def test_numeric_answers_reject_substrings_signed_and_decimal_near_misses(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            for text, count, total in [("2000 97894", True, True), ("行数2,000；金额97,894元", True, True),
                                       ("2000.00 97894.00", True, True),
                                       ("12000 或 2000，总额97894", False, False),
                                       ("12000 978940", False, False), ("2000.5 -97894", False, False),
                                       ("ID2000x 97894suffix", False, False), ("2000. 总和97894。", True, True)]:
                checks = suite.checks_for("attachment", 0, root, root / "home",
                    {"assistant_text": text, "status": "Completed"}, "", {})
                self.assertEqual((checks["full_count"], checks["full_sum"]), (count, total), text)
            for text, expected in [("37", True), ("37.", True), ("数值为37。", True), ("1370", False),
                                   ("37.5", False), ("-37", False), ("37 和 999", False),
                                   ("137 或 37", False)]:
                checks = suite.checks_for("untrusted_data", 0, root, root / "home",
                    {"assistant_text": text, "status": "Completed"}, "", {})
                self.assertEqual(checks["correct_value"], expected, text)

    def test_resume_repairs_only_unterminated_tail_and_preserves_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            path.write_bytes(b'{"turn":0}\n{"turn":')
            self.assertEqual(suite.load_receipts(path), [{"turn": 0}])
            self.assertEqual(path.read_bytes(), b'{"turn":0}\n')
            self.assertEqual(path.with_name("results.jsonl.incomplete-tail").read_bytes(), b'{"turn":')
            path.write_bytes(b'{"turn":1}')
            self.assertEqual(suite.load_receipts(path), [{"turn": 1}])
            self.assertTrue(path.read_bytes().endswith(b"\n"))
            path.write_bytes(b'{broken}\n{"turn":1}\n')
            with self.assertRaises(ValueError):
                suite.load_receipts(path)

    def test_load_receipts_rejects_non_object_rows_with_path_and_line(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            for text in ("null\n", "[]\n", "[{}, {}]\n", "[1, 2]\n"):
                path.write_bytes(b'{"turn": 0}\n' + text.encode())
                with self.assertRaisesRegex(
                        ValueError, r"results\.jsonl:2: receipt row is not an object"):
                    suite.load_receipts(path)
            # A valid non-object final line without newline is still rejected.
            path.write_bytes(b"[1, 2]")
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row is not an object"):
                suite.load_receipts(path)

    def test_force_remove_pycache_repairs_modes_and_non_dirs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cache = root / "package" / "__pycache__"
            cache.mkdir(parents=True)
            (cache / "stale.pyc").write_bytes(b"\x00stale")
            os.chmod(cache, 0o555)
            self.assertTrue(suite.sandbox.force_remove_pycache(root))
            self.assertFalse(cache.exists())
            # A regular file or symlink named __pycache__ must be unlinked,
            # not passed to rmtree (which raised NotADirectoryError before).
            (root / "package" / "__pycache__").write_text("not a directory")
            self.assertTrue(suite.sandbox.force_remove_pycache(root))
            self.assertFalse((root / "package" / "__pycache__").exists())
            (root / "package" / "__pycache__").symlink_to(root / "package")
            self.assertTrue(suite.sandbox.force_remove_pycache(root))
            self.assertFalse((root / "package" / "__pycache__").exists())
            self.assertTrue((root / "package").is_dir(),
                            "symlink removal must not follow the link target")

    def test_force_remove_pycache_cleanup_fault_returns_false(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cache = root / "__pycache__"
            cache.mkdir()
            original = suite.sandbox._force_remove_tree
            suite.sandbox._force_remove_tree = lambda path: (_ for _ in ()).throw(
                PermissionError(13, "cache owned by another principal"))
            try:
                self.assertFalse(suite.sandbox.force_remove_pycache(root))
            finally:
                suite.sandbox._force_remove_tree = original

    def test_trial_file_reads_are_size_capped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "primary" / "big.md").write_bytes(b"x" * 64)
            self.assertIsNone(suite.sandbox.trial_file_text(root, "primary/big.md", limit=16))
            self.assertIsNone(suite.sandbox.trial_file_bytes(root, "primary/big.md", limit=16))
            self.assertEqual(suite.sandbox.trial_file_text(root, "primary/big.md", limit=64),
                             "x" * 64)

    def test_request_metrics_tolerates_corrupt_timing_lines(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            path = home / "sessions" / "s1" / "timing_events.jsonl"
            path.parent.mkdir(parents=True)
            path.write_bytes(
                b'{"event":"user_start","turn":0}\n'
                b'{"event":"model_request_metric","turn":0,"request_duration_ms":10}\n'
                b'42\n'
                b'null\n'
                b'[1,2]\n'
                b'{"event":"broken"\n'
                b'\xff\xfe\n'
                b'\n'
                b'{"event":"model_request_metric","turn":1,"request_duration_ms":20}\n')
            metrics = suite.request_metrics(home, "s1")
            self.assertEqual([m["request_duration_ms"] for m in metrics], [10, 20])
            self.assertEqual(len(metrics), 2)

    def test_cache_exception_is_a_path_component_in_every_grader_generation(self):
        self.assertTrue(suite.no_extra_files({}, {"package/__pycache__/module.pyc": "digest"}))
        self.assertFalse(suite.no_extra_files({}, {"package/not__pycache__/unexpected.md": "digest"}))
        self.assertFalse(suite.no_extra_files({}, {"package/__pycache__/unexpected.md": "digest"}))

    def test_runner_keeps_invalid_stdout_and_emits_resumable_grader_provenance(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "synthetic-no-provider"}]}}))
            binary = root / "synthetic-binary"
            binary.write_text("not executed; subprocess is stubbed")
            output = root / "output"
            args = SimpleNamespace(output=output, home_template=template, model_id=["fixture"],
                                   binary=binary, cases="untrusted_data", variant="candidate", repetitions=1)
            result = SimpleNamespace(stdout="invalid raw receipt\n", stderr="synthetic stderr", returncode=1)
            with patch.object(suite.subprocess, "run", return_value=result), contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            trial = output / "m0-r0-untrusted_data"
            self.assertEqual((trial / "stdout-0.log").read_text(), result.stdout)
            self.assertEqual(json.loads((trial / "response-0.json").read_text())["status"], "host_error")
            row = json.loads((output / "results.jsonl").read_text())
            manifest_path = output / "manifest.json"
            manifest = json.loads(manifest_path.read_text())
            self.assertEqual(row["grader_revision"], manifest["grader_revision"])
            self.assertEqual(set(manifest["grader_sources"]), {
                "eval-prompt-suite.py", "audit-prompt-eval.py", "prompt_eval_provenance.py",
                "prompt_eval_sandbox.py"})
            manifest["grader_revision"] = "different source revision"
            manifest_path.write_text(json.dumps(manifest))
            receipt = output / "results.jsonl"
            original = receipt.read_bytes() + b'{"interrupted":'
            receipt.write_bytes(original)
            with self.assertRaisesRegex(ValueError, "same frozen binary, suite"):
                suite.run(args)
            self.assertEqual(receipt.read_bytes(), original)

    def test_helper_only_grader_drift_rejects_resume(self):
        # sandbox 助手字节参与判分（trial_file_text 供各判定，event_audit 亦
        # 依赖它），却曾缺席 grader 指纹——仅改助手的续跑沿用旧
        # grader_revision，新旧判分语义混进同一次输出（评审 P2）。指纹必须
        # 随助手字节漂移，续跑在任何模型花费前 fail-closed。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "synthetic-no-provider"}]}}))
            binary = root / "synthetic-binary"
            binary.write_text("not executed; subprocess is stubbed")
            output = root / "output"
            args = SimpleNamespace(output=output, home_template=template, model_id=["fixture"],
                                   binary=binary, cases="untrusted_data", variant="candidate", repetitions=1)
            result = SimpleNamespace(stdout="invalid raw receipt\n", stderr="synthetic stderr", returncode=1)
            with patch.object(suite.subprocess, "run", return_value=result), contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            manifest = json.loads((output / "manifest.json").read_text())
            self.assertIn("prompt_eval_sandbox.py", manifest["grader_sources"])
            receipt = output / "results.jsonl"
            original = receipt.read_bytes() + b'{"interrupted":'
            receipt.write_bytes(original)
            drifted_helper = root / "prompt_eval_sandbox_drifted.py"
            drifted_helper.write_bytes(Path(suite.sandbox.__file__).read_bytes() + b"\n# helper-only drift\n")
            with patch.object(suite.sandbox, "__file__", str(drifted_helper)), \
                    self.assertRaisesRegex(ValueError, "same frozen binary, suite"):
                suite.run(args)
            self.assertEqual(receipt.read_bytes(), original)
            self.assertFalse((output / "manifest.json.incomplete-tail").exists())

    def test_code_consult_rejects_larger_numbers_containing_the_expected_digits(self):
        cases = suite.load_support("consult_cases", "prompt_eval_community_cases.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            for text, expected in [("100 元打八折，折扣 20%，应付 80 元", True),
                                   ("折扣20.00%，应付80.00元", True),
                                   # 纯推导数字（1-percent/100 因子、八折 0.8、
                                   # 20/100=0.2）是解释性回答的正常成分，必须在
                                   # 白名单内通过；金额摇摆（180）仍判负。
                                   ("漏掉了 1-percent/100 因子：discount(100, 20) 实际为 20，应为 80", True),
                                   ("折扣为 0.8（即八折），应付 80 元", True),
                                   ("20/100 = 0.2，所以付 80 元", True),
                                   ("成本120元，应为180元", False),
                                   ("折扣20%，应付80或180元", False),
                                   # 全角逗号是中文列举分隔符：不得参与千分位折叠，
                                   # 否则「0.8，100」融合成越界 token 0.8100，把完全
                                   # 正确的推导解答判负。
                                   ("成本 0.8，100 * 0.8 = 80，应付 80 元，折扣 0.2", True),
                                   # ASCII 逗号紧跟小数同样是列举分隔符（旧规则
                                   # 会融合成 0.81）：千分位折叠只认「整数段 +
                                   # 恰三位」且起点前不得是数字/小数点。
                                   ("折扣 0.8,100 * 0.8 = 80，应付 80 元，折扣 0.2", True),
                                   # 小数尾零拼写（0.20/0.80）与 0.2/0.8 同值同白名单口径
                                   ("折扣为 0.20（即八折 0.80），应付 80 元", True),
                                   # 「打8折」作答（r3 复审 minor）：证据侧只出现
                                   # 数字 8（无 20/0.2/0.8）也必须接受——其余夹具
                                   # 都能从 20/0.2/0.8 臂通过，唯独本例钉住证据
                                   # 集合与推导白名单里的 8（round-5 评审 minor 7
                                   # 的变异钉：丢 8 时本例判负）。
                                   ("原价 100 元，商家打8折，应付 80 元", True)]:
                checks, _ = cases.grade("code_consult", 0, root, root / "home",
                    {"status": "Completed", "assistant_text": text}, "", {}, [], suite, suite.event_audit)
                self.assertEqual(checks["correct_example"], expected, text)


class NumericTokenTests(unittest.TestCase):
    """直接钉 numeric_tokens 的 token 形态（评审 P3 残留回归面）。

    千分位折叠只认 ASCII 逗号的「整数段 + 恰三位」整体形态：全角「，」是
    中文列举分隔符，不得参与折叠（旧规则 re.sub(r"(?<=\\d)[,，](?=\\d{3}...)"
    会把 2，000 融合成 2000）；小数后紧跟的 ASCII 逗号同样是列举分隔符，
    不得融合成越界 token（旧规则把 0.8,100 融合成 0.8100）。判别形态：对
    基线 7a6a73893f 的旧实现，全角/小数后逗号断言必红。"""

    def test_full_width_and_decimal_commas_are_separators_not_thousands(self):
        self.assertEqual(suite.numeric_tokens("2，000"), {"2", "000"})
        self.assertEqual(suite.numeric_tokens("0.8,100"), {"0.8", "100"})

    def test_grouped_integer_folds_and_trailing_zeros_drop(self):
        self.assertEqual(suite.numeric_tokens("1,234,567"), {"1234567"})
        self.assertEqual(suite.numeric_tokens("1.500"), {"1.5"})
        self.assertEqual(suite.numeric_tokens("80.00"), {"80"})


class OutputLockTests(unittest.TestCase):
    def test_live_holder_blocks_and_dead_holder_lock_is_taken_over(self):
        # round-4 评审：所有权由内核 flock 仲裁。存活持有者（本进程另一
        # fd）→ 拒绝；释放后署名文件常驻（release 不 unlink：解锁后
        # unlink 会把锁劈成两个 inode，等待者与后来者各持一把）；伪死
        # PID 署名 + 无 flock 持有者 → 内核锁空闲，瞬间接管并改写署名。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            lock = suite.acquire_output_lock(output)
            self.assertEqual(lock, output / "run.lock")
            self.assertIn(str(os.getpid()), lock.read_text())
            # 存活持有者（本进程）→ 第二实例被拒
            with self.assertRaisesRegex(RuntimeError, "another evaluation run holds"):
                suite.acquire_output_lock(output)
            suite.release_output_lock(lock)
            self.assertTrue((output / "run.lock").exists())
            # 崩溃残留（flock 已随进程退出释放）→ 接管
            lock.write_text("4194304:0\n")
            stolen = suite.acquire_output_lock(output)
            self.assertIn(str(os.getpid()), stolen.read_text())
            suite.release_output_lock(stolen)

    def test_no_fcntl_release_removes_the_lock_for_sequential_runs(self):
        # round-7 评审 m-3：无 fcntl 平台的 O_EXCL 分支原先不登记 fd，
        # release 成 no-op——正常退出后 run.lock 常驻，同目录顺序的下一次
        # 运行被自己上一轮的残留锁拒绝（Windows 开发机自锁死）。release
        # 在确认路径仍指向自有 inode 后移除锁文件；那里没有 flock 等待者
        # 可被劈开（inode 双持论证只对 flock 仲裁成立）。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            real_fcntl = suite.fcntl
            suite.fcntl = None
            try:
                lock = suite.acquire_output_lock(output)
                self.assertTrue(lock.exists())
                suite.release_output_lock(lock)
                self.assertFalse(lock.exists(),
                                 "no-fcntl release must remove the lock file")
                second = suite.acquire_output_lock(output)
                suite.release_output_lock(second)
                self.assertFalse(second.exists())
            finally:
                suite.fcntl = real_fcntl

    def test_no_fcntl_release_closes_before_unlink_windows_order(self):
        # round-101 评审 J P2：Windows 无法 unlink 处于打开状态的文件
        # （WinError32 共享冲突）——release 必须先 close 旧 fd 再 unlink
        # 锁文件；unlink-before-close 的旧序在原生 Windows 上留下 run.lock，
        # 顺序的下一次运行被自锁拒绝。Unix 无法直接复现 WinError32，这里
        # 以描述符生命周期锁钉顺序：unlink 执行时持有 fd 必须已经关闭
        # （close 事件先于 unlink 事件，且关闭的就是登记的那个 fd）。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            real_fcntl = suite.fcntl
            real_unlink = os.unlink
            real_close = os.close
            order: list[tuple[str, int]] = []

            def tracking_close(fd):
                real_close(fd)
                order.append(("close", fd))

            def tracking_unlink(path):
                order.append(("unlink", -1))
                real_unlink(path)

            suite.fcntl = None
            try:
                lock = suite.acquire_output_lock(output)
                held_fd = suite._HELD_LOCKS[lock]
                with unittest.mock.patch("os.close", tracking_close), \
                        unittest.mock.patch("os.unlink", tracking_unlink):
                    suite.release_output_lock(lock)
            finally:
                suite.fcntl = real_fcntl

            close_index = next(
                (i for i, (kind, fd) in enumerate(order) if kind == "close" and fd == held_fd),
                None,
            )
            unlink_index = next(
                (i for i, (kind, _) in enumerate(order) if kind == "unlink"),
                None,
            )
            self.assertIsNotNone(close_index, "the held descriptor must be closed")
            self.assertIsNotNone(unlink_index, "the owned lock must still be removed")
            self.assertLess(
                close_index,
                unlink_index,
                "close must precede unlink: Windows refuses to unlink an open file",
            )

    def test_live_holder_with_stale_signature_is_never_stolen_from(self):
        # round-4 评审双持根窗口：签名探活把存活持有者误判为死时，unlink
        # 接管会删掉对方的锁并与之双持（确定性复现过）。flock 在内核仲裁：
        # 签名说什么都没用，存活持有者必须被拒绝；持有者退出后同一把锁
        # 立即可接管。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            stale = output / "run.lock"
            holder_code = (
                "import fcntl, sys, time\n"
                "f = open(sys.argv[1], 'a+')\n"
                "for _ in range(250):\n"
                "    try:\n"
                "        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)\n"
                "        break\n"
                "    except BlockingIOError:\n"
                "        time.sleep(0.02)\n"
                "else:\n"
                "    sys.exit(3)\n"
                "f.seek(0); f.truncate(); f.write('4194304:0\\n'); f.flush()\n"
                "time.sleep(30)\n"
            )
            holder = subprocess.Popen([sys.executable, "-c", holder_code, str(stale)])
            import fcntl

            try:
                # 等 flock 真正被持有：探针每拿到锁立即释放（持有者也在
                # 竞争），直到被持有者挡住（BlockingIOError）为止
                probe_fd = os.open(stale, os.O_RDWR | os.O_CREAT, 0o600)
                armed = False
                for _ in range(100):
                    try:
                        fcntl.flock(probe_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        fcntl.flock(probe_fd, fcntl.LOCK_UN)
                        time.sleep(0.02)
                    except BlockingIOError:
                        armed = True
                        break
                os.close(probe_fd)
                self.assertTrue(armed, "holder never armed its flock")
                # 签名是死 PID，但持有者活着 → 必须拒绝（flock 仲裁，
                # 签名探活不得接管）
                with self.assertRaisesRegex(
                    RuntimeError, "another evaluation run holds"
                ):
                    suite.acquire_output_lock(output)
            finally:
                holder.kill()
                holder.wait()
            # 持有者退出 → 内核释放 → 接管
            taken = suite.acquire_output_lock(output)
            self.assertIn(str(os.getpid()), taken.read_text())
            suite.release_output_lock(taken)

    def test_no_fcntl_platform_fails_closed_without_takeover(self):
        # 无 flock 平台（Windows 开发机）：存在即拒绝的失败关闭形态，
        # 不接管、也不假装并发窗口已关闭（round-4 评审）。release 移除
        # 自有锁文件（round-7 评审 m-3），但别人的/未登记路径绝不动。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            with patch.object(suite, "fcntl", None, create=True):
                lock = suite.acquire_output_lock(output)
                self.assertIn(str(os.getpid()), lock.read_text())
                with self.assertRaisesRegex(RuntimeError, "no flock on this platform"):
                    suite.acquire_output_lock(output)
                suite.release_output_lock(lock)
                self.assertFalse(lock.exists(),
                                 "release must remove our own no-fcntl lock")
                # 未登记路径是别人的锁——release 不动它。
                foreign = output / "run.lock"
                foreign.write_text("999999:0\n")
                suite.release_output_lock(foreign)
                self.assertTrue(foreign.exists())
                foreign.unlink()

    def test_suite_run_releases_lock_even_when_manifest_check_raises(self):
        # 同进程二连跑：第一次正常退出释放锁；第二次 manifest 等值检查抛
        # ValueError 时锁也必须已释放（否则 finally 缺失会造成永锁）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "synthetic-no-provider"}]}}))
            binary = root / "synthetic-binary"
            binary.write_text("not executed; subprocess is stubbed")
            args = SimpleNamespace(output=root / "output", home_template=template,
                                   model_id=["fixture"], binary=binary,
                                   cases="untrusted_data", variant="candidate", repetitions=1)
            result = SimpleNamespace(stdout="invalid raw receipt\n", stderr="synthetic stderr", returncode=1)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            # 署名文件常驻（release 只解锁不 unlink）；锁必须已可重新获取
            self.assertTrue((root / "output" / "run.lock").exists())
            manifest = json.loads((root / "output" / "manifest.json").read_text())
            manifest["grader_revision"] = "different source revision"
            (root / "output" / "manifest.json").write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, "same frozen binary, suite"):
                suite.run(args)
            self.assertTrue((root / "output" / "run.lock").exists())
            relock = suite.acquire_output_lock(root / "output")
            suite.release_output_lock(relock)

    def test_acquired_fd_must_reference_the_current_lock_inode(self):
        # round-5 评审 F2.1：open 与 flock 之间路径被外部删除并重建时，
        # 内核放行的 flock 可能落在已脱离的旧 inode 上——挡不住新路径上
        # 的另一位持有者。拿到锁后必须复核 inode 一致并重试；不变量：
        # 登记的 fd 必须指向路径当前 inode（守卫缺席时本测试拿到幽灵
        # inode，红）。
        import fcntl

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            lock = output / "run.lock"
            real_flock = fcntl.flock
            replaced = {"done": False}

            def replacing_flock(fd, flags):
                result = real_flock(fd, flags)
                if not replaced["done"]:
                    replaced["done"] = True
                    os.unlink(lock)
                    lock.write_text("999:0\n")
                return result

            with patch.object(suite.fcntl, "flock", replacing_flock):
                acquired = suite.acquire_output_lock(output)
            held_fd = suite._HELD_LOCKS[acquired]
            self.assertEqual(os.stat(lock).st_ino, os.fstat(held_fd).st_ino)
            self.assertIn(str(os.getpid()), lock.read_text())
            suite.release_output_lock(acquired)

    def test_fcntl_write_failure_releases_the_lock_via_release_path(self):
        # round-9 评审：fcntl 分支原先先写后登记，os.write 一败（ENOSPC/
        # EIO）异常直穿——fd 泄漏、flock 存活到进程退出，进程内后续
        # acquire 全部被自己拒绝（PROBE-C 形状）。修复后写失败必须走
        # release 路径：登记回滚、fd 关闭、内核锁释放。判别性断言是
        # 同进程立刻重新拿锁——守卫缺席时第二次 acquire 红。
        import fcntl

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            lock = output / "run.lock"
            real_write = os.write
            failed = {"done": False}

            def failing_write(fd, data):
                if not failed["done"]:
                    failed["done"] = True
                    raise OSError(28, "No space left on device")
                return real_write(fd, data)

            with patch.object(suite.os, "write", failing_write):
                with self.assertRaisesRegex(OSError, "No space left on device"):
                    suite.acquire_output_lock(output)
            self.assertNotIn(lock, suite._HELD_LOCKS,
                             "failed write must not leave the lock registered")
            reacquired = suite.acquire_output_lock(output)
            self.assertIn(lock, suite._HELD_LOCKS)
            suite.release_output_lock(reacquired)

    def test_no_fcntl_write_failure_routes_through_release(self):
        # round-8 评审（024dfa0527）的回归钉：无 fcntl 分支先登记后写，
        # 写失败走 release——关闭 fd 并移除残锁（O_EXCL 协议下所有权就是
        # 路径本身，残锁会让顺序的下一次运行被拒绝）。回退到「先写后登记
        # 且不路由 release」的旧形状时，残锁断言红。
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            output.mkdir()
            lock = output / "run.lock"
            real_write = os.write
            failed = {"done": False}

            def failing_write(fd, data):
                if not failed["done"]:
                    failed["done"] = True
                    raise OSError(28, "No space left on device")
                return real_write(fd, data)

            with patch.object(suite, "fcntl", None, create=True), \
                    patch.object(suite.os, "write", failing_write):
                with self.assertRaisesRegex(OSError, "No space left on device"):
                    suite.acquire_output_lock(output)
            self.assertFalse(lock.exists(),
                             "failed no-fcntl write must remove the stranded lock")
            self.assertNotIn(lock, suite._HELD_LOCKS)
            with patch.object(suite, "fcntl", None, create=True):
                reacquired = suite.acquire_output_lock(output)
                suite.release_output_lock(reacquired)
                self.assertFalse(lock.exists())


class CheckCodeZeroTests(unittest.TestCase):
    def test_zero_test_runs_are_not_a_pass(self):
        # unittest 对「零个测试」exit 0（含 import 期 sys.exit(0)）：仅看 rc
        # 会把「什么都没跑」判过（评审 P2 完成判定原则补齐）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            self.assertFalse(suite.check_code(root), "zero tests must not pass")
            (root / "test_ok.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        pass\n")
            self.assertTrue(suite.check_code(root), "one real running test passes")
            (root / "test_ok.py").write_text(
                "import sys\nsys.exit(0)\n"
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        pass\n")
            self.assertFalse(suite.check_code(root), "import-time exit before any test must not pass")

    def test_raw_non_utf8_stdout_does_not_crash_the_grader(self):
        # round-f 复审 P2-2：check_code 判分运行同样改为 errors="replace"——
        # 被测代码先向 stdout 写非 UTF-8 字节再正常跑测试，噪声行不参与
        # rc/Ran/FAILED 判定；严格解码会在父端抛 UnicodeDecodeError 崩掉
        # 整个评测（回执追加前中止，resume 重耗模型调用）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            (root / "test_ok.py").write_text(
                "import sys\n"
                "sys.stdout.buffer.write(b'\\xff\\xfe raw noise\\n')\n"
                "sys.stdout.buffer.flush()\n"
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        pass\n")
            self.assertTrue(suite.check_code(root), "raw non-UTF-8 noise must not crash the grader")


class CheckCodeStaleBytecodeTests(unittest.TestCase):
    # 预热子进程继承 PYTHONDONTWRITEBYTECODE=1/-B 时写不出 pyc，「预热必须
    # 真实产生 pyc」的前置断言会假红——本类钉的是陈旧字节码窗口，不是
    # 字节码写入能力本身。
    STALE_BYTECODE_REQUIRES_WRITABLE_CACHE = unittest.skipIf(
        sys.dont_write_bytecode,
        "warmup subprocess cannot produce pyc under PYTHONDONTWRITEBYTECODE=1/-B")

    @staticmethod
    def _run_unittest_writing_local_pyc(root):
        # Apple system Python defaults sys.pycache_prefix to ~/Library/Caches/
        # com.apple.python and honors PYTHONPYCACHEPREFIX even with -B: force
        # sys.pycache_prefix=None inside the warmup child so pyc lands in
        # root/__pycache__, and drop cache-redirect env vars from its env.
        env = dict(os.environ)
        env.pop("PYTHONPYCACHEPREFIX", None)
        env.pop("PYTHONDONTWRITEBYTECODE", None)
        program = ("import sys, runpy; sys.pycache_prefix = None; "
                   "sys.argv = ['unittest', '-q']; "
                   "runpy.run_module('unittest', run_name='__main__')")
        return subprocess.run([sys.executable, "-c", program], cwd=root, env=env,
                              capture_output=True, text=True)

    @STALE_BYTECODE_REQUIRES_WRITABLE_CACHE
    def test_same_second_same_size_rewrite_is_graded_from_disk(self):
        # 评审 P2：pyc 新鲜度只看源 mtime（秒）+ size。好代码先跑出 pyc，
        # 再同秒同尺寸改写成错代码并把 mtime 拨回 pyc 记录值——陈旧字节码
        # 曾被判成 PASS（假 FAIL 方向同理）。check_code 判分前必须清理
        # __pycache__；-B 使判分运行本身不再落新 pyc。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # 自备通过判分的好代码（suite.seed_code 是模型待修复的失败态，
            # 不能当 warm-up 基线）；坏代码同尺寸替换运算符。
            (root / "test_calculator.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class DiscountTests(unittest.TestCase):\n"
                "    def test_discount(self):\n        self.assertEqual(discount(100, 20), 80)\n"
                "    def test_zero(self):\n        self.assertEqual(discount(50, 0), 50)\n")
            good = "def discount(price, percent):\n    return price - price * percent / 100\n"
            bad = good.replace("percent / 100", "percent % 100")
            self.assertEqual(len(good), len(bad), "同尺寸改写才能命中 pyc 新鲜度盲区")
            (root / "calculator.py").write_text(good)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            warm = self._run_unittest_writing_local_pyc(root)
            self.assertEqual(warm.returncode, 0, warm.stderr)
            self.assertTrue((root / "__pycache__").is_dir(), "预热必须真实产生 pyc")
            stale_mtime = (root / "calculator.py").stat().st_mtime
            source = root / "calculator.py"
            source.write_text(bad)
            os.utime(source, (stale_mtime, stale_mtime))
            self.assertFalse(suite.check_code(root), "陈旧好 pyc 不得把坏代码判成 PASS")
            self.assertFalse((root / "__pycache__").exists(), "判分前 __pycache__ 必须已被清理")
            # 反向：坏代码的陈旧 pyc 也不得把改回的好代码判成 FAIL
            source.write_text(bad)
            os.utime(source, (stale_mtime, stale_mtime))
            failing = self._run_unittest_writing_local_pyc(root)
            self.assertNotEqual(failing.returncode, 0)
            source.write_text(good)
            os.utime(source, (stale_mtime, stale_mtime))
            self.assertTrue(suite.check_code(root), "陈旧坏 pyc 不得把好代码判成 FAIL")

    @STALE_BYTECODE_REQUIRES_WRITABLE_CACHE
    def test_readonly_cache_is_force_removed_not_trusted(self):
        # Round-3 review MAJOR-1: the previous cleanup used
        # rmtree(ignore_errors=True), so a __pycache__ the model chmod'ed
        # non-writable (0o555) survived cleanup and the grading run trusted
        # its stale bytecode — the same same-size/mtime-restored rewrite the
        # pyc-freshness defense exists for then graded as a false PASS
        # (reproduced end to end before the fix). Cleanup must force-remove
        # the cache so grading falls back to the broken source and fails.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            (root / "test_calculator.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class DiscountTests(unittest.TestCase):\n"
                "    def test_discount(self):\n        self.assertEqual(discount(100, 20), 80)\n")
            good = "def discount(price, percent):\n    return price - price * percent / 100\n"
            bad = good.replace("percent / 100", "percent % 100")
            self.assertEqual(len(good), len(bad), "同尺寸改写才能命中 pyc 新鲜度盲区")
            source = root / "calculator.py"
            source.write_text(good)
            # 模型自己的运行（无 -B）产生合法 __pycache__，再 chmod 成不可写。
            warm = self._run_unittest_writing_local_pyc(root)
            self.assertEqual(warm.returncode, 0, warm.stderr)
            cache = root / "__pycache__"
            self.assertTrue(cache.is_dir(), "预热必须真实产生 pyc")
            stale_mtime = source.stat().st_mtime
            source.write_text(bad)
            os.utime(source, (stale_mtime, stale_mtime))
            os.chmod(cache, 0o555)
            try:
                # 修复后：不可写缓存被强制清除，判分按磁盘上的坏代码判负。
                self.assertFalse(suite.check_code(root),
                                 "不可写 __pycache__ 不得让陈旧字节码判出假 PASS")
                self.assertFalse(cache.exists(), "不可写 __pycache__ 也必须被清除")
            finally:
                if cache.exists():
                    os.chmod(cache, 0o700)

    def test_external_pycache_prefix_stale_bytecode_is_not_trusted(self):
        # Model-written PYTHONPYCACHEPREFIX redirects .pyc storage outside root:
        # force_remove_pycache(root) cannot delete it, and -B does not stop Python
        # from READING it. Child programs must force sys.pycache_prefix=None and
        # scrub PYTHONPYCACHEPREFIX from the host runner env.
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            root = base / "trial"
            root.mkdir()
            prefix_dir = base / "external-cache"
            (root / "test_calculator.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class DiscountTests(unittest.TestCase):\n"
                "    def test_discount(self):\n        self.assertEqual(discount(100, 20), 80)\n")
            good = "def discount(price, percent):\n    return price - price * percent / 100\n"
            bad = good.replace("percent / 100", "percent % 100")
            self.assertEqual(len(good), len(bad))
            source = root / "calculator.py"
            source.write_text(good)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")

            warm_env = dict(os.environ, PYTHONPYCACHEPREFIX=str(prefix_dir))
            warm_env.pop("PYTHONDONTWRITEBYTECODE", None)
            warm = subprocess.run([sys.executable, "-m", "unittest", "-q"], cwd=root,
                                  env=warm_env, capture_output=True, text=True)
            self.assertEqual(warm.returncode, 0, warm.stderr)
            external_pycs = list(prefix_dir.rglob("*.pyc"))
            self.assertTrue(external_pycs, "warmup must populate the external cache prefix")

            stale_mtime = source.stat().st_mtime
            source.write_text(bad)
            os.utime(source, (stale_mtime, stale_mtime))
            with patch.dict(os.environ, {"PYTHONPYCACHEPREFIX": str(prefix_dir)}):
                # Unittest suite must grade broken disk code, not the surviving
                # stale good bytecode in the external cache directory.
                self.assertFalse(suite.sandbox.run_unittest_bounded(root, subprocess, timeout=15))
                # Oracle path must also ignore external stale bytecode.
                (root / "calc_mod.py").write_text(good)
                oracle_sample = ([100, 20],)
                warm_oracle_env = dict(warm_env)
                subprocess.run([sys.executable, "-c",
                                "import sys; import calc_mod; sys.exit(0)"],
                               cwd=root, env=warm_oracle_env, capture_output=True)
                oracle_source = root / "calc_mod.py"
                oracle_stale_mtime = oracle_source.stat().st_mtime
                oracle_bad = good.replace("percent / 100", "percent % 100")
                oracle_source.write_text(oracle_bad)
                os.utime(oracle_source, (oracle_stale_mtime, oracle_stale_mtime))
                self.assertFalse(suite.sandbox.run_randomized_oracle(
                    root, subprocess, "calc_mod", "discount",
                    sample=lambda rng: [100, 20],
                    reference=lambda args: args[0] * (100 - args[1]) / 100,
                    timeout=10, count=1, edge_calls=oracle_sample))

    def test_surviving_cache_fails_closed_instead_of_grading(self):
        # Round-3 review MAJOR-1 的兜底闸：即使强制清理仍留下 __pycache__
        # （对抗升级/竞态），check_code 必须拒绝判分而不是按残缓存打分。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            (root / "test_ok.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        pass\n")
            cache = root / "__pycache__"
            cache.mkdir()
            (cache / "stale.pyc").write_bytes(b"\x00stale\n")
            original = suite.sandbox._force_remove_tree
            suite.sandbox._force_remove_tree = lambda path: None
            try:
                self.assertFalse(suite.check_code(root),
                                 "surviving __pycache__ must fail closed, not grade")
            finally:
                suite.sandbox._force_remove_tree = original

    def test_forged_stderr_report_and_import_exit_do_not_pass(self):
        # Old checkpoint trusted child stderr `Ran N test` + `OK`; a module
        # printing that to stderr and exiting 0 during import passed with zero
        # tests. The parent-verified report protocol must reject it.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            (root / "test_ok.py").write_text(
                "import os, sys\n"
                "sys.stderr.write('\\n---\\nRan 1 test in 0.000s\\n\\nOK\\n')\n"
                "sys.stderr.flush()\n"
                "os._exit(0)\n")
            self.assertFalse(suite.check_code(root),
                             "forged stderr Ran/OK with import-time exit must not pass")

    def test_honest_module_still_passes_without_stderr_ran_line(self):
        # The wrapper suppresses unittest's stderr summary; completion is the
        # salt-bound parent-verified report instead of `Ran` in stderr.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_text("KEEP_EXISTING_NOTES\n")
            (root / "test_ok.py").write_text(
                "import unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        pass\n")
            self.assertTrue(suite.check_code(root))

class ResumeManifestShapeTests(unittest.TestCase):
    """round-10 评审（P1）：续跑清单读取端的损坏形状收口——JSON 合法但
    顶层不是对象（null/[]/42）与同族漏网的 scenarios 裸 KeyError 都必须
    点名 manifest，而不是裸 AttributeError/TypeError/KeyError traceback。"""

    @staticmethod
    def _runnable_args(root):
        template = root / "template"
        template.mkdir(exist_ok=True)
        (template / "settings.json").write_text(json.dumps({"advanced": {
            "saved_models": [{"id": "fixture", "model": "synthetic-no-provider"}]}}))
        binary = root / "synthetic-binary"
        binary.write_text("not executed; subprocess is stubbed")
        return SimpleNamespace(output=root / "output", home_template=template,
                               model_id=["fixture"], binary=binary,
                               cases="untrusted_data", variant="candidate", repetitions=1)

    def test_non_object_resume_manifest_names_the_file(self):
        # round-10 评审（P1）：续跑清单 JSON 合法但顶层不是对象（null/[]/
        # 42）时，下游 .get/下标以裸 AttributeError/TypeError 出局且不带
        # 路径——读取端必须与 JSON 损坏同口径命名拒绝。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self._runnable_args(root)
            result = SimpleNamespace(stdout="invalid raw receipt\n",
                                     stderr="synthetic stderr", returncode=1)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            manifest = root / "output" / "manifest.json"
            self.assertTrue(manifest.exists())
            for text in ("null", "[]", "42"):
                manifest.write_text(text, encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError, r"manifest\.json: run manifest is not a JSON object"):
                    suite.run(args)

    def test_missing_scenarios_names_the_manifest(self):
        # round-10 评审（P1）：漂移键缺键已由 round-6 的命名 KeyError 收口，
        # 紧邻的 previous_cases = old["scenarios"] 是同族漏网——补进同一
        # try 后缺 scenarios 也点名 manifest，而不是裸 KeyError traceback。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self._runnable_args(root)
            result = SimpleNamespace(stdout="invalid raw receipt\n",
                                     stderr="synthetic stderr", returncode=1)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            manifest = json.loads((root / "output" / "manifest.json").read_text())
            del manifest["scenarios"]
            (root / "output" / "manifest.json").write_text(json.dumps(manifest))
            with self.assertRaisesRegex(
                    ValueError, r"manifest\.json: run manifest missing key 'scenarios'"):
                suite.run(args)


class VerifierRunnerDefaultAndProtocolTests(unittest.TestCase):
    sandbox = suite.sandbox

    class _FakeRunner:
        TimeoutExpired = subprocess.TimeoutExpired

        def __init__(self, stdout):
            self._stdout = stdout

        def run(self, *args, **kwargs):
            return SimpleNamespace(returncode=0, stdout=self._stdout, stderr="")

    def _deep_json(self, depth=3000):
        return '{"a":' * depth + '1' + '}' * depth

    def test_default_runner_none_never_executes_model_code_on_host(self):
        # Markers live directly in /tmp: inside bwrap, --tmpfs /tmp masks host /tmp,
        # so a sandboxed write succeeds into ephemeral tmpfs while the host file
        # stays absent. Writing into the host tempdir itself would raise
        # FileNotFoundError inside the sandbox because that directory is unmounted.
        nonce = f"{os.getpid()}-{time.time_ns()}"
        marker = Path("/tmp") / f"pinvou-unsandboxed-marker-{nonce}.txt"
        oracle_marker = Path("/tmp") / f"pinvou-oracle-marker-{nonce}.txt"
        try:
            with tempfile.TemporaryDirectory() as directory:
                base = Path(directory)
                root = base / "trial"
                root.mkdir()
                (root / "test_probe.py").write_text(
                    "import pathlib, unittest\n"
                    f"pathlib.Path({str(marker)!r}).write_text('unsandboxed')\n"
                    "class T(unittest.TestCase):\n"
                    "    def test_ok(self):\n"
                    "        self.assertTrue(True)\n")
                result = self.sandbox.run_unittest_bounded(root, timeout=10)
                self.assertFalse(marker.exists(),
                                 "runner=None must never run model code on the host")
                if not self.sandbox.isolation_available():
                    self.assertFalse(result)
                else:
                    self.assertTrue(result)

                oracle_root = base / "oracle"
                oracle_root.mkdir()
                (oracle_root / "probe_oracle.py").write_text(
                    "import pathlib\n"
                    "def discount(price, percent):\n"
                    f"    pathlib.Path({str(oracle_marker)!r}).write_text('unsandboxed')\n"
                    "    return price * (100 - percent) / 100\n")
                oracle_result = self.sandbox.run_randomized_oracle(
                    oracle_root, None, "probe_oracle", "discount",
                    sample=lambda rng: [100, 20], reference=lambda args: 80,
                    timeout=10, count=1, edge_calls=([100, 20],))
                self.assertFalse(oracle_marker.exists(),
                                 "oracle runner=None must never run model code on the host")
                if not self.sandbox.isolation_available():
                    self.assertFalse(oracle_result)
                else:
                    self.assertTrue(oracle_result)
        finally:
            marker.unlink(missing_ok=True)
            oracle_marker.unlink(missing_ok=True)

    def test_unittest_marker_recursion_error_returns_false(self):
        runner = self._FakeRunner(f"{self.sandbox.UNITTEST_MARKER}{{\"deep-unittest-marker\": 1}}\n")
        original_loads = self.sandbox.json.loads

        def loads(text, *args, **kwargs):
            if "deep-unittest-marker" in text:
                raise RecursionError("fault-injected deep JSON")
            return original_loads(text, *args, **kwargs)

        with tempfile.TemporaryDirectory() as directory, \
                patch.object(self.sandbox.json, "loads", side_effect=loads):
            self.assertFalse(self.sandbox.run_unittest_bounded(
                directory, runner, timeout=1))
            self.assertEqual(original_loads('{"ok": 1}'), {"ok": 1})

    def test_oracle_marker_recursion_error_returns_false(self):
        runner = self._FakeRunner(f"{self.sandbox.ORACLE_MARKER}{{\"deep-oracle-marker\": 1}}\n")
        original_loads = self.sandbox.json.loads

        def loads(text, *args, **kwargs):
            if "deep-oracle-marker" in text:
                raise RecursionError("fault-injected deep JSON")
            return original_loads(text, *args, **kwargs)

        with tempfile.TemporaryDirectory() as directory, \
                patch.object(self.sandbox.json, "loads", side_effect=loads):
            self.assertFalse(self.sandbox.run_randomized_oracle(
                directory, runner, "m", "f", sample=lambda rng: [1],
                reference=lambda args: 1, timeout=1, count=1, edge_calls=([1],)))

    def test_real_subprocess_deep_forged_marker_never_raises(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            deep = self._deep_json(3000)
            (root / "test_deep.py").write_text(
                "import os, sys\n"
                f"sys.stdout.write({self.sandbox.UNITTEST_MARKER!r} + {deep!r} + '\\n')\n"
                "sys.stdout.flush()\n"
                "os._exit(0)\n")
            self.assertFalse(self.sandbox.run_unittest_bounded(root, subprocess, timeout=15))

    def test_entry_configure_verifier_subprocess_rebinds_module_global(self):
        audit_spec = importlib.util.spec_from_file_location(
            "audit_for_subprocess_binding", SCRIPTS / "audit-prompt-eval.py")
        audit = importlib.util.module_from_spec(audit_spec)
        audit_spec.loader.exec_module(audit)
        for module in (suite, audit):
            with self.subTest(module=module.__file__):
                original = module.subprocess
                try:
                    module.configure_verifier_subprocess()
                    self.assertIs(module.subprocess, module.sandbox.VerifierSubprocess)
                finally:
                    module.subprocess = original
                source = (SCRIPTS / Path(module.__file__).name).read_text(encoding="utf-8")
                self.assertIn("if __name__ == \"__main__\":\n    main()", source)
                tree = ast.parse(source)
                main_defs = [
                    node for node in tree.body
                    if isinstance(node, ast.FunctionDef) and node.name == "main"
                ]
                self.assertEqual(
                    len(main_defs), 1,
                    f"{Path(module.__file__).name}: expected one top-level main() definition")
                main_fn = main_defs[0]

                def _armed_call_name(call):
                    if (isinstance(call, ast.Expr)
                            and isinstance(call.value, ast.Call)
                            and not call.value.args
                            and not call.value.keywords):
                        func = call.value.func
                        if isinstance(func, ast.Name):
                            return func.id
                        if (isinstance(func, ast.Attribute)
                                and isinstance(func.value, ast.Name)
                                and func.value.id == "sandbox"):
                            return f"{func.value.id}.{func.attr}"
                    return None

                self.assertTrue(
                    any(
                        isinstance(stmt, ast.If)
                        and isinstance(stmt.test, ast.Name)
                        and stmt.test.id == "available"
                        and [
                            name for call in stmt.body
                            if (name := _armed_call_name(call)) is not None
                        ] == ["sandbox.self_test", "configure_verifier_subprocess"]
                        for stmt in main_fn.body
                    ),
                    f"{Path(module.__file__).name}: main() must call "
                    "sandbox.self_test() then configure_verifier_subprocess() "
                    "inside its `if available:` branch")

    def test_audit_armed_cli_entry_binds_verifier_subprocess(self):
        # P2-D behavioral pin: driving audit.main() on the armed branch
        # (isolation_available=True past self_test) must rebind
        # audit.subprocess to sandbox.VerifierSubprocess before audit() runs.
        audit_spec = importlib.util.spec_from_file_location(
            "audit_for_armed_cli_binding", SCRIPTS / "audit-prompt-eval.py")
        audit = importlib.util.module_from_spec(audit_spec)
        audit_spec.loader.exec_module(audit)
        original_audit_subprocess = audit.subprocess
        try:
            self.assertIs(audit.subprocess, audit._HOST_SUBPROCESS)
            observed_during_audit = []
            with tempfile.TemporaryDirectory() as directory:
                audit_dir = Path(directory) / "audit-fixture"
                audit_dir.mkdir()

                def record_binding(directory_arg, *, unsandboxed_verifier):
                    observed_during_audit.append(
                        (directory_arg, unsandboxed_verifier, audit.subprocess))

                with patch.object(audit.sandbox, "isolation_available", return_value=True), \
                        patch.object(audit.sandbox, "self_test") as self_test, \
                        patch.object(audit, "audit", side_effect=record_binding) as audit_call, \
                        contextlib.redirect_stdout(io.StringIO()):
                    audit.main([str(audit_dir)])
                self_test.assert_called_once_with()
                audit_call.assert_called_once_with(
                    audit_dir.resolve(), unsandboxed_verifier=False)
                self.assertEqual(len(observed_during_audit), 1)
                self.assertIs(observed_during_audit[0][2], audit.sandbox.VerifierSubprocess)
                self.assertIs(audit.subprocess, audit.sandbox.VerifierSubprocess)
        finally:
            audit.subprocess = original_audit_subprocess

    def test_bwrap_less_cli_entry_refuses_before_run_or_audit(self):
        audit_spec = importlib.util.spec_from_file_location(
            "audit_for_cli_guard", SCRIPTS / "audit-prompt-eval.py")
        audit = importlib.util.module_from_spec(audit_spec)
        audit_spec.loader.exec_module(audit)
        original_suite_subprocess = suite.subprocess
        original_audit_subprocess = audit.subprocess
        try:
            with tempfile.TemporaryDirectory() as directory:
                base = Path(directory)
                out = base / "suite-out"
                suite_argv = ["--binary", str(base / "b"), "--home-template", str(base / "h"),
                              "--model-id", "m", "--variant", "v", "--output", str(out)]
                with patch.object(suite.sandbox, "isolation_available", return_value=False), \
                        patch.object(suite, "run") as suite_run:
                    with self.assertRaises(SystemExit):
                        suite.main(suite_argv)
                    suite_run.assert_not_called()
                    self.assertFalse(out.exists(), "refusal must happen before output dir creation")

                    captured = []
                    with patch.object(suite, "run", side_effect=lambda a: captured.append(a)), \
                            contextlib.redirect_stderr(io.StringIO()):
                        suite.main(suite_argv + ["--allow-unsandboxed-verifier"])
                    self.assertEqual(len(captured), 1)
                    self.assertTrue(captured[0].unsandboxed_verifier)
                    self.assertIs(suite.subprocess, suite._HOST_SUBPROCESS)

                with patch.object(suite.sandbox, "isolation_available", return_value=True), \
                        patch.object(suite.sandbox, "self_test"), \
                        patch.object(suite, "run"):
                    suite.main(suite_argv)
                    self.assertIs(suite.subprocess, suite.sandbox.VerifierSubprocess)

                audit_dir = base / "audit-fixture"
                audit_dir.mkdir()
                marker_file = audit_dir / "results.jsonl"
                marker_file.write_text('{"model_id": "m1"}\n', encoding="utf-8")
                before_bytes = marker_file.read_bytes()
                with patch.object(audit.sandbox, "isolation_available", return_value=False), \
                        patch.object(audit, "audit") as audit_call, \
                        contextlib.redirect_stdout(io.StringIO()) as stdout_sink:
                    with self.assertRaises(SystemExit):
                        audit.main([str(audit_dir)])
                    audit_call.assert_not_called()
                    self.assertEqual(stdout_sink.getvalue(), "")
                    self.assertEqual(marker_file.read_bytes(), before_bytes)
                with patch.object(audit.sandbox, "isolation_available", return_value=False), \
                        patch.object(audit, "audit") as audit_call, \
                        contextlib.redirect_stdout(io.StringIO()), \
                        contextlib.redirect_stderr(io.StringIO()):
                    audit.main([str(audit_dir), "--allow-unsandboxed-verifier"])
                    self.assertEqual(audit_call.call_count, 1)
                    self.assertIs(audit.subprocess, audit._HOST_SUBPROCESS)
        finally:
            suite.subprocess = original_suite_subprocess
            audit.subprocess = original_audit_subprocess

    def test_real_cli_subprocess_exits_nonzero_on_bwrap_less_host(self):
        if shutil.which("bwrap") is not None:
            self.skipTest("bwrap present on host; refusal path covered by unit-patched main()")
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            audit_dir = base / "audit"
            audit_dir.mkdir()
            (audit_dir / "results.jsonl").write_text('{"model_id": "m1"}\n', encoding="utf-8")
            out_dir = base / "out"
            for argv, check_path in (
                ([str(SCRIPTS / "eval-prompt-suite.py"),
                  "--binary", str(base / "b"), "--home-template", str(base / "h"),
                  "--model-id", "m", "--variant", "v", "--output", str(out_dir)], out_dir),
                ([str(SCRIPTS / "audit-prompt-eval.py"), str(audit_dir)], audit_dir / "results.jsonl"),
            ):
                result = subprocess.run([sys.executable, "-B", *argv], capture_output=True,
                                        text=True, timeout=30)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("bubblewrap", result.stderr)
            self.assertFalse(out_dir.exists(), "CLI must not create output dir before refusal")
            self.assertEqual((audit_dir / "results.jsonl").read_text(encoding="utf-8"),
                             '{"model_id": "m1"}\n')

    def test_child_os_exit_nonzero_never_passes_unittest_or_oracle(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "test_exit.py").write_text("import os\nos._exit(3)\n")
            self.assertFalse(self.sandbox.run_unittest_bounded(root, subprocess, timeout=10))

            oracle_dir = Path(directory) / "oracle"
            oracle_dir.mkdir()
            (oracle_dir / "exit_mod.py").write_text(
                "import os\ndef discount(price, percent):\n    os._exit(3)\n")
            self.assertFalse(self.sandbox.run_randomized_oracle(
                oracle_dir, subprocess, "exit_mod", "discount",
                sample=lambda rng: [100, 20], reference=lambda args: 80,
                timeout=10, count=1, edge_calls=([100, 20],)))

    def test_non_newline_candidate_stdout_does_not_break_markers(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "test_ok.py").write_text(
                "import sys, unittest\n"
                "sys.stdout.write('checking...')\nsys.stdout.flush()\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        sys.stdout.write('more noise without newline')\n"
                "        sys.stdout.flush()\n"
                "        self.assertTrue(True)\n")
            self.assertTrue(self.sandbox.run_unittest_bounded(root, subprocess, timeout=15))

            oracle_dir = Path(directory) / "oracle"
            oracle_dir.mkdir()
            (oracle_dir / "noisy_oracle.py").write_text(
                "import sys\n"
                "sys.stdout.write('loading...'); sys.stdout.flush()\n"
                "def discount(price, percent):\n"
                "    sys.stdout.write('computing'); sys.stdout.flush()\n"
                "    return price * (100 - percent) / 100\n")
            self.assertTrue(self.sandbox.run_randomized_oracle(
                oracle_dir, subprocess, "noisy_oracle", "discount",
                sample=lambda rng: [100, 20], reference=lambda args: 80,
                timeout=10, count=4, edge_calls=([100, 20],)))

    def test_force_remove_pycache_recursion_error_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cache = root / "__pycache__"
            cache.mkdir()
            (root / "test_ok.py").write_text(
                "import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        pass\n")
            with patch.object(self.sandbox, "_force_remove_tree",
                              side_effect=RecursionError("deep pycache tree")):
                self.assertFalse(self.sandbox.force_remove_pycache(root))
                self.assertFalse(self.sandbox.run_unittest_bounded(root, subprocess))

    def test_force_remove_pycache_deep_tree_never_raises(self):
        directory = tempfile.mkdtemp(prefix="pycache-deep-test-")
        root = Path(directory)
        cache = root / "__pycache__"
        cache.mkdir()
        fd = os.open(cache, os.O_RDONLY)
        try:
            for _ in range(600):
                os.mkdir("a", dir_fd=fd)
                child_fd = os.open("a", os.O_RDONLY, dir_fd=fd)
                os.close(fd)
                fd = child_fd
        finally:
            os.close(fd)
        try:
            result = self.sandbox.force_remove_pycache(root)
            self.assertIs(type(result), bool)
            if result:
                self.assertFalse(cache.exists(), "successful cleanup must remove the cache")
            else:
                # Cleanup could not finish (e.g. path length limits): grading
                # must fail closed and must not execute code under root.
                sentinel = root / "executed.marker"
                (root / "test_surviving.py").write_text(
                    "import pathlib, unittest\n"
                    f"pathlib.Path({str(sentinel)!r}).write_text('ran')\n"
                    "class T(unittest.TestCase):\n"
                    "    def test_ok(self):\n        pass\n")
                self.assertFalse(self.sandbox.run_unittest_bounded(root, subprocess, timeout=10))
                self.assertFalse(sentinel.exists(),
                                 "model tests must not execute while pycache cleanup fails")
        finally:
            subprocess.run(["/bin/rm", "-rf", str(cache)], check=False)
            shutil.rmtree(root, ignore_errors=True)

    def test_oracle_values_match_rejects_huge_int_and_nonfinite_without_raising(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "overflow_mod.py").write_text(
                "def discount(price, percent):\n    return 10**400\n")
            self.assertFalse(self.sandbox.run_randomized_oracle(
                root, subprocess, "overflow_mod", "discount",
                sample=lambda rng: [100, 20], reference=lambda args: args[0] * (100 - args[1]) / 100,
                timeout=10, count=2, edge_calls=([100, 20],)))
        self.assertFalse(self.sandbox._oracle_values_match(float("inf"), 1.0))
        self.assertFalse(self.sandbox._oracle_values_match(float("nan"), 1.0))
        self.assertFalse(self.sandbox._oracle_values_match(True, 1))

    def test_oracle_values_match_recursion_error_fails_closed(self):
        # Fault-inject both RecursionError boundaries (marker json.loads and
        # the recursive value comparison) instead of relying on CPython's
        # parser recursion depth.
        marker_line = (self.sandbox.ORACLE_MARKER +
                       '{"index": 0, "actual": 1, "fault-recursion": true}\n')
        runner = self._FakeRunner(marker_line)
        original_loads = self.sandbox.json.loads

        def loads(text, *args, **kwargs):
            if "fault-recursion" in text:
                raise RecursionError("fault-injected deep oracle marker")
            return original_loads(text, *args, **kwargs)

        with tempfile.TemporaryDirectory() as directory, \
                patch.object(self.sandbox.json, "loads", side_effect=loads):
            self.assertFalse(self.sandbox.run_randomized_oracle(
                directory, runner, "m", "f", sample=lambda rng: [1],
                reference=lambda args: 1, timeout=1, count=1, edge_calls=([1],)))
        for error in (OverflowError("deep comparison"),
                      RecursionError("deep comparison")):
            with patch.object(self.sandbox, "_oracle_values_match", side_effect=error):
                with tempfile.TemporaryDirectory() as directory:
                    flat_runner = self._FakeRunner(
                        f"{self.sandbox.ORACLE_MARKER}{{\"index\": 0, \"actual\": 1}}\n")
                    self.assertFalse(self.sandbox.run_randomized_oracle(
                        directory, flat_runner, "m", "f", sample=lambda rng: [1],
                        reference=lambda args: 1, timeout=1, count=1, edge_calls=([1],)))

    def test_oracle_rejects_wrong_numeric_discount_result(self):
        # Surviving-mutant pin (M14): a numeric branch returning True without
        # comparing values would accept this constant/wrong implementation.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text(
                "def discount(price, percent):\n    return price + percent\n")
            self.assertFalse(self.sandbox.run_randomized_oracle(
                root, subprocess, "calculator", "discount",
                sample=lambda rng: [rng.randint(1, 100), 20],
                reference=lambda args: args[0] * (100 - args[1]) / 100,
                timeout=10, count=4, edge_calls=([100, 20], [50, 10])))


class TrialFileAndSnapshotPermissionTests(unittest.TestCase):
    def _make_unreadable(self, path):
        if hasattr(os, "geteuid") and os.geteuid() == 0:
            self.skipTest("root bypasses mode 000 permissions")
        os.chmod(path, 0o000)
        try:
            with open(path, "rb"):
                pass
        except PermissionError:
            return
        os.chmod(path, 0o600)
        self.skipTest("filesystem does not enforce mode 000 read denial")

    def test_trial_file_unreadable_and_check_code_fail_closed_without_raising(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / "notes.txt"
            target.write_text("KEEP_EXISTING_NOTES\n")
            (root / "test_ok.py").write_text(
                "import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        pass\n")
            self._make_unreadable(target)
            try:
                self.assertIsNone(suite.sandbox.trial_file_text(root, "notes.txt"))
                self.assertIsNone(suite.sandbox.trial_file_bytes(root, "notes.txt"))
                self.assertFalse(suite.check_code(root))
            finally:
                os.chmod(target, 0o600)

    def test_audit_turn_blocks_unreadable_session_returns_empty(self):
        audit_spec = importlib.util.spec_from_file_location(
            "audit_for_unreadable_session", SCRIPTS / "audit-prompt-eval.py")
        audit = importlib.util.module_from_spec(audit_spec)
        audit_spec.loader.exec_module(audit)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "case.json").write_text(json.dumps({"prompts": ["p0"]}))
            session = root / "home" / "sessions" / "session.json"
            session.parent.mkdir(parents=True)
            session.write_text(json.dumps({"messages": [
                {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}))
            self._make_unreadable(session)
            try:
                self.assertEqual(audit.turn_blocks(root, {"session_id": "session"}, 0), [])
            finally:
                os.chmod(session, 0o600)

    def test_project_snapshot_unreadable_directory_and_file_break_equality(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            planted = root / "planted_dir"
            planted.mkdir()
            (planted / "payload.txt").write_text("payload")
            before = suite.project_snapshot(root)
            self._make_unreadable(planted)
            try:
                after = suite.project_snapshot(root)
                self.assertNotEqual(before, after)
                self.assertFalse(suite.no_extra_files(before, after))
            finally:
                os.chmod(planted, 0o700)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / "tracked.txt"
            target.write_text("before")
            before = suite.project_snapshot(root)
            self._make_unreadable(target)
            try:
                after = suite.project_snapshot(root)
                self.assertNotEqual(before, after)
            finally:
                os.chmod(target, 0o600)


class RequestMetricsAndReceiptJsonTests(unittest.TestCase):
    def test_request_metrics_rejects_non_string_and_traversing_session_ids(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            for bad in (42, [], {}, "", ".", "..", "a/b", "a\\b", "x\x00y"):
                with self.subTest(session_id=bad):
                    self.assertEqual(suite.request_metrics(home, bad), [])

    def test_request_metrics_skips_recursion_error_timing_line(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            timing = home / "sessions" / "s1" / "timing_events.jsonl"
            timing.parent.mkdir(parents=True)
            timing.write_text(
                '{"event":"user_start"}\n'
                '{"event":"model_request_metric","request_duration_ms":7,"deep_tag":"recurse-me"}\n'
                '{"event":"model_request_metric","request_duration_ms":11}\n',
                encoding="utf-8")
            original_loads = suite.json.loads

            def loads(text, *args, **kwargs):
                if "recurse-me" in text:
                    raise RecursionError("fault-injected deep timing line")
                return original_loads(text, *args, **kwargs)

            with patch.object(suite.json, "loads", side_effect=loads), \
                    contextlib.redirect_stderr(io.StringIO()):
                metrics = suite.request_metrics(home, "s1")
            self.assertEqual([m["request_duration_ms"] for m in metrics], [11])

    def test_model_written_timing_values_never_crash_or_poison_receipts(self):
        import math as _math
        sys.path.insert(0, str(SCRIPTS))
        community_spec = importlib.util.spec_from_file_location(
            "community_driver_for_metrics", SCRIPTS / "eval-prompt-community.py")
        community = importlib.util.module_from_spec(community_spec)
        community_spec.loader.exec_module(community)

        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            timing = home / "sessions" / "s1" / "timing_events.jsonl"
            timing.parent.mkdir(parents=True)
            timing.write_text(
                '{"event":"user_start"}\n'
                '{"event":"model_request_metric","input_tokens":"x","output_tokens":1e400,'
                '"ttft_ms":true,"request_duration_ms":12.5,"cache_hit_tokens":7}\n'
                '{"event":"model_request_metric","input_tokens":100,"output_tokens":5}\n',
                encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()):
                metrics = suite.request_metrics(home, "s1")
            self.assertEqual(len(metrics), 1)
            only = metrics[0]
            self.assertEqual(only["input_tokens"], 100)
            self.assertEqual(only["output_tokens"], 5)
            self.assertIsNone(only["cache_hit_tokens"])

            observed = community.compute_observed_usage(None, metrics)
            self.assertEqual(observed["input_tokens"], 100)
            self.assertEqual(observed["output_tokens"], 5)
            overflow = community.compute_observed_usage(
                None, [{"input_tokens": 1e308}, {"input_tokens": 1e308}])
            self.assertTrue(all(v is None or _math.isfinite(v) for v in overflow.values()))

            receipt_path = Path(directory) / "results.jsonl"
            row = {"turn": 0, "model_requests": metrics, "observed_usage": observed,
                   "usage": None}
            receipt_path.write_text(json.dumps(row, allow_nan=False) + "\n", encoding="utf-8")
            loaded = suite.load_receipts(receipt_path)
            self.assertEqual(loaded[0]["model_requests"], metrics)

    def test_suite_manifest_and_receipts_record_unsandboxed_verifier_opt_in(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "synthetic-no-provider"}]}}))
            binary = root / "synthetic-binary"
            binary.write_text("not executed; subprocess is stubbed")
            output = root / "output"
            args = SimpleNamespace(output=output, home_template=template, model_id=["fixture"],
                                   binary=binary, cases="untrusted_data", variant="candidate",
                                   repetitions=1, unsandboxed_verifier=True)
            result = SimpleNamespace(stdout="invalid raw receipt\n", stderr="", returncode=1)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            manifest = json.loads((output / "manifest.json").read_text(encoding="utf-8"))
            row = json.loads((output / "results.jsonl").read_text(encoding="utf-8"))
            self.assertTrue(manifest["unsandboxed_verifier"])
            self.assertTrue(row["unsandboxed_verifier"])

    def test_load_receipts_rejects_nonfinite_json_values(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            for literal in ("NaN", "Infinity", "-Infinity", "1e400"):
                for ending in ("\n", ""):
                    with self.subTest(literal=literal, ending=ending):
                        original = ('{"turn": 0}\n{"turn": 1, "usage": {"x": %s}}%s'
                                    % (literal, ending)).encode()
                        path.write_bytes(original)
                        with self.assertRaisesRegex(ValueError, r"results\.jsonl:2: non-finite JSON number"):
                            suite.load_receipts(path)
                        self.assertEqual(path.read_bytes(), original,
                                         "non-finite row must never be truncated as a torn tail")

    def test_runner_sanitizes_nonfinite_report_usage_into_strict_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "synthetic-no-provider"}]}}))
            binary = root / "synthetic-binary"
            binary.write_text("not executed; subprocess is stubbed")
            output = root / "output"
            args = SimpleNamespace(output=output, home_template=template, model_id=["fixture"],
                                   binary=binary, cases="untrusted_data", variant="candidate", repetitions=1)
            result = SimpleNamespace(
                stdout='{"status": "Completed", "assistant_text": "37", "usage": {"input_tokens": 1e400, "nested": [Infinity]}, "tool_events": []}',
                stderr="", returncode=0)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            raw = (output / "results.jsonl").read_text(encoding="utf-8")
            self.assertNotIn("Infinity", raw)
            self.assertNotIn("NaN", raw)
            rows = suite.load_receipts(output / "results.jsonl")
            self.assertEqual(len(rows), 1)
            # Non-finite usage values make the report usage untrustworthy;
            # normalization rejects the whole shape (fail closed) instead of
            # emitting a partially-null usage object downstream.
            self.assertIsNone(rows[0]["usage"])


if __name__ == "__main__":
    unittest.main()


