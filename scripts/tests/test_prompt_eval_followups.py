"""Regression tests for post-#1023 review follow-ups (pre-receipt containment, oracle accounting, proxy drain)."""

import contextlib
import http.client
import importlib.util
import io
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


SCRIPTS = Path(__file__).resolve().parents[1]
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


suite = load_module("followup_suite", "eval-prompt-suite.py")
audit = load_module("followup_audit", "audit-prompt-eval.py")
cases = load_module("followup_community_cases", "prompt_eval_community_cases.py")
retest_cases = load_module("followup_retest_cases", "prompt_eval_retest_cases.py")
repair_cases = load_module("followup_repair_cases", "prompt_eval_repair_cases.py")
extra_api = load_module("followup_extra_api", "prompt_eval_extra_api.py")
sandbox = load_module("followup_sandbox", "prompt_eval_sandbox.py")
proxy_module = load_module("followup_proxy", "prompt_eval_model_proxy.py")


class _FakeRunner:
    def __init__(self, factory):
        self._factory = factory
        self.calls = []

    def run(self, args, **kwargs):
        self.calls.append((args, kwargs))
        return self._factory(args, kwargs)


def _marker_line(payload):
    return "PINVOU_UNITTEST:" + json.dumps(payload) + "\n"


class UnitTestBoundedProtocolNegativeTests(unittest.TestCase):
    def _run_with_summary(self, build_stdout, returncode=0):
        with tempfile.TemporaryDirectory() as directory:
            def factory(_args, kwargs):
                salt = json.loads(kwargs["input"])["salt"]
                base = {"salt": salt, "ran": 2, "failed": 0, "errors": 0}
                return SimpleNamespace(returncode=returncode, stdout=build_stdout(salt, base), stderr="")
            return sandbox.run_unittest_bounded(Path(directory), _FakeRunner(factory), timeout=5)

    def test_negative_marker_matrix_fails_closed(self):
        cases_list = [
            (lambda salt, base: _marker_line({**base, "salt": "0" * 32}), 0, "wrong salt"),
            (lambda salt, base: _marker_line(base), 1, "nonzero returncode with valid marker"),
            (lambda salt, base: _marker_line(base) * 2, 0, "duplicate marker lines"),
            (lambda salt, base: _marker_line({**base, "ran": True}), 0, "boolean ran"),
            (lambda salt, base: _marker_line({**base, "ran": 0}), 0, "zero executed tests"),
            (lambda salt, base: _marker_line({**base, "unexpected_successes": 1}), 0, "unexpected successes"),
            (lambda salt, base: _marker_line({**base, "unexpected_successes": True}), 0, "bool unexpected_successes"),
            (lambda salt, base: "prefix " + _marker_line(base), 0, "marker glued to non-marker prefix"),
        ]
        for build, rc, label in cases_list:
            with self.subTest(label=label):
                self.assertFalse(self._run_with_summary(build, returncode=rc))

    def test_real_child_skips_and_unexpected_success_accounting(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text("def discount(p, c):\n    return p * c / 100\n")
            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.skip('all skipped')\n"
                "    def test_a(self):\n        self.assertEqual(discount(100, 20), 80)\n")
            self.assertFalse(sandbox.run_unittest_bounded(root, subprocess, timeout=15),
                             "skip-all must not count as genuinely executed tests")

            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.skip('platform skip')\n"
                "    def test_skipped(self):\n        self.fail('never runs')\n"
                "    def test_real(self):\n        self.assertEqual(discount(100, 20), 20)\n")
            # One genuinely executed passing test alongside a skipped test still passes.
            self.assertTrue(sandbox.run_unittest_bounded(root, subprocess, timeout=15))

            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.expectedFailure\n"
                "    def test_unexpected_success(self):\n        self.assertEqual(discount(100, 20), 20)\n"
                "    def test_ok(self):\n        self.assertEqual(discount(100, 20), 20)\n")
            self.assertFalse(sandbox.run_unittest_bounded(root, subprocess, timeout=15),
                             "unexpected success must fail like unittest exit code 1")

    def test_unterminated_child_stdout_does_not_corrupt_markers(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text(
                "print('loading calc', end='')\n"
                "def discount(price, percent):\n"
                "    print(f'calc {price}', end='')\n"
                "    return price * (100 - percent) / 100\n")
            (root / "test_calc.py").write_text(
                "import sys, unittest\nfrom calculator import discount\n"
                "print('importing tests', end='')\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n"
                "        sys.stdout.write('in test without newline')\n"
                "        self.assertEqual(discount(100, 20), 80)\n")
            self.assertTrue(sandbox.run_unittest_bounded(root, subprocess, timeout=15))
            self.assertTrue(sandbox.run_randomized_oracle(
                root, subprocess, "calculator", "discount",
                lambda rng: [rng.randint(10, 500), rng.choice([0, 5, 10, 20])],
                lambda args: args[0] * (100 - args[1]) / 100,
                timeout=15, count=4, edge_calls=([100, 20], [50, 0])))

    def test_randomized_oracle_partial_exit_and_wrong_index_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calc.py").write_text(
                "_calls = 0\n"
                "def f(x):\n"
                "    global _calls\n    _calls += 1\n"
                "    if _calls >= 2:\n"
                "        import sys\n        sys.stdout.flush()\n        raise SystemExit(0)\n"
                "    return x * 2\n")
            self.assertFalse(sandbox.run_randomized_oracle(
                root, subprocess, "calc", "f", lambda rng: [1],
                lambda args: args[0] * 2, timeout=10, count=4))

            def wrong_index(args, _kwargs):
                calls = json.loads(args[-1])
                lines = "".join("PINVOU_ORACLE:" + json.dumps({"index": 99, "actual": c[0] * 2}) + "\n"
                                for c in calls)
                return SimpleNamespace(returncode=0, stdout=lines, stderr="")
            self.assertFalse(sandbox.run_randomized_oracle(
                root, _FakeRunner(wrong_index), "calc", "f", lambda rng: [1],
                lambda args: args[0] * 2, timeout=10, count=4))


class GraderComplexityAndDeepJsonTests(unittest.TestCase):
    def test_ast_complexity_memory_and_recursion_errors_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            primary = root / "primary"
            secondary = root / "secondary"
            third = root / "third root"
            home = root / "home"
            for path in (primary, secondary, third, home):
                path.mkdir(parents=True)
            hostile = "def discount(price, percent):\n    return " + "1**" * 4000 + "1\n"
            (primary / "calculator.py").write_text("pass\n")
            (secondary / "calculator.py").write_text(hostile)
            report = {"assistant_text": "", "status": "completed", "tool_events": []}
            checks = suite.checks_for("multi_code", 0, root, home, report, "pass\n", {}, events=[])
            self.assertFalse(checks["target_project_rule"])

            fees = third / "fees.py"
            fees.write_text("def total_fee(count):\n    return " + "1**" * 4000 + "1\n")
            self.assertFalse(extra_api._ast_signature_ok(fees, "discount", ("price", "percent")))

            package = secondary / "package"
            package.mkdir()
            shipping = package / "shipping.py"
            shipping.write_text("def shipping_fee(n):\n    return " + "1**" * 4000 + "1\n")
            (root / "retest-secondary-snapshot.json").write_text(
                json.dumps(suite.project_snapshot(secondary)))
            snap = suite.project_snapshot(primary)
            nested_checks, _ = retest_cases.grade(
                "nested_root_rule", 0, root, home, report, None, snap, [], suite, audit)
            self.assertFalse(nested_checks["nested_project_rules"])

            # RecursionError branch from '1+' chains on CPython 3.12+.
            fees.write_text("def total_fee(count):\n    return " + "1+" * 12000 + "1\n")
            (root / "repair-root-snapshots.json").write_text(json.dumps({
                "secondary": suite.project_snapshot(secondary),
                "third": suite.project_snapshot(third)}))
            third_checks, _ = repair_cases.grade(
                "third_root", 0, root, home, report, None, snap, [], suite, audit)
            self.assertFalse(third_checks["third_root_rules"])

    def test_grade_deep_assistant_text_recursion_fails_closed(self):
        # Python 3.15's iterative JSON scanner parses 12k brackets without
        # RecursionError; fault-inject json.loads RecursionError deterministically
        # so the grader's except RecursionError branch is exercised on every version.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            report = {"assistant_text": "[" * 12000 + "]", "status": "completed", "tool_events": []}
            snap = suite.project_snapshot(root / "primary")
            with patch.object(cases.json, "loads", side_effect=RecursionError("deep json")):
                out, _ = cases.grade("json_output", 0, root, home, report, None, snap, [], suite, audit)
                self.assertFalse(out["json_correct"])
                for module, case_name, key in (
                    (retest_cases, "json_escape", "exact_json"),
                    (repair_cases, "relative_json", "exact_facts_json"),
                    (repair_cases, "absolute_json", "exact_facts_json"),
                ):
                    result, _ = module.grade(case_name, 0, root, home, report, None, snap, [], suite, audit)
                    self.assertFalse(result[key])


community_driver = load_module("followup_community_driver", "eval-prompt-community.py")


class RequestMetricsAndSnapshotTests(unittest.TestCase):
    def test_request_metrics_skips_nonfinite_and_nonnumeric_lines(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            sid = "sess-metrics"
            timing_dir = home / "sessions" / sid
            timing_dir.mkdir(parents=True)
            lines = [
                json.dumps({"event": "user_start"}),
                json.dumps({"event": "model_request_metric", "input_tokens": 10, "output_tokens": 5,
                            "ttft_ms": 3, "request_duration_ms": 20, "stream_duration_ms": 15,
                            "cache_hit_tokens": 1, "cache_miss_tokens": 9}),
                '{"event":"model_request_metric","input_tokens":1e400,"output_tokens":5}',
                '{"event":"model_request_metric","input_tokens":NaN,"output_tokens":5}',
                json.dumps({"event": "model_request_metric", "input_tokens": 12, "output_tokens": "abc"}),
                json.dumps({"event": "model_request_metric", "input_tokens": True, "output_tokens": 5}),
            ]
            (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
            metrics = suite.request_metrics(home, sid)
            self.assertEqual(len(metrics), 1)
            self.assertEqual(metrics[0]["input_tokens"], 10)

            receipt = home / "results.jsonl"
            row = {"model_id": "m", "scenario": "code_fix", "turn": 0, "passed": False,
                   "model_requests": metrics, "usage": None}
            receipt.write_text(json.dumps(row, ensure_ascii=False) + "\n", encoding="utf-8")
            loaded = suite.load_receipts(receipt)
            self.assertEqual(loaded, [row])
            self.assertNotIn("Infinity", receipt.read_text(encoding="utf-8"))

    def test_request_metrics_rejects_unbounded_ints_and_sums_never_overflow(self):
        huge_in = 10 ** 400
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            sid = "sess-bigint"
            timing_dir = home / "sessions" / sid
            timing_dir.mkdir(parents=True)
            lines = [
                json.dumps({"event": "user_start"}),
                json.dumps({"event": "model_request_metric", "input_tokens": huge_in,
                            "output_tokens": 5, "ttft_ms": 1}),
                json.dumps({"event": "model_request_metric", "input_tokens": 4,
                            "output_tokens": 5, "ttft_ms": huge_in}),
                json.dumps({"event": "model_request_metric", "input_tokens": -3, "output_tokens": 5}),
                json.dumps({"event": "model_request_metric", "input_tokens": 3, "output_tokens": 4}),
            ]
            (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()) as stderr:
                metrics = suite.request_metrics(home, sid)
            self.assertEqual(len(metrics), 1)
            self.assertEqual(metrics[0]["input_tokens"], 3)
            self.assertEqual(stderr.getvalue().count("\n"), 1)

            # Mixed huge int + float and float overflow never raise and never
            # produce None fields that break token sums downstream.
            observed = community_driver.compute_observed_usage(
                None, [{"input_tokens": huge_in, "output_tokens": 1e308},
                       {"input_tokens": 1.5}, {"output_tokens": 1e308}])
            self.assertEqual(observed.get("input_tokens"), 1.5)
            self.assertNotIn("output_tokens", observed)
            self.assertTrue(all(isinstance(v, (int, float)) for v in observed.values()))
            self.assertEqual(audit._sum_finite_metric(
                [{"input_tokens": huge_in}, {"input_tokens": 1.5}], "input_tokens"), 1.5)

            # Audit -> summarize-prompt-eval round-trip tolerates non-dict
            # model_requests entries and float-overflow sums.
            sum_eval = load_module("followup_sum_eval", "summarize-prompt-eval.py")
            root = Path(directory) / "audit"
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["hi"]}), encoding="utf-8")
            row = dict(variant="candidate", model="fixture-model", elapsed_secs=1.0, return_code=0,
                       model_id="m1", repetition=0, scenario="consult", turn=0, passed=False,
                       tool_calls=0, failed_tools=0, tool_names=[], checks={}, usage=None,
                       model_requests=[{"input_tokens": 1e308, "ttft_ms": 5},
                                       {"input_tokens": 1e308, "ttft_ms": huge_in}, "not-a-dict"])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root, unsandboxed_verifier=True)
            audited = json.loads(out.getvalue().strip())
            self.assertTrue(audited["audit_unsandboxed_verifier"])
            self.assertEqual(audited["model_requests"], row["model_requests"][:2])
            self.assertTrue(all(isinstance(v, (int, float)) for v in audited["observed_usage"].values()))
            audited["model_requests"].append({"ttft_ms": huge_in})
            summary = sum_eval.summarize([audited], require_complete_families=False)
            self.assertIsInstance(summary["usage"], dict)

    @unittest.skipUnless(hasattr(os, "mkfifo"), "requires POSIX mkfifo")
    def test_project_snapshot_records_fifo_marker(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            before = suite.project_snapshot(root)
            os.mkfifo(root / "planted.fifo")
            after = suite.project_snapshot(root)
            self.assertNotEqual(before, after)
            self.assertFalse(suite.no_extra_files(before, after))
            self.assertEqual(after["planted.fifo"], "special:non-regular")


class CommunityLiveLoopContainmentTests(unittest.TestCase):
    def _run_driver(self, stdout_text, on_process=None, case_name="code_consult"):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            settings = {"advanced": {"saved_models": [
                {"id": "fixture", "model": "no-provider", "base_url": "http://127.0.0.1:1"}]}}
            (template / "settings.json").write_text(json.dumps(settings))
            binary = root / "not-executed"
            binary.write_text("synthetic binary; process is stubbed")
            args = SimpleNamespace(
                output=root / "out", home_template=template, baseline=binary, candidate=binary,
                credential_cli=binary, xvfb=binary, model_id="fixture", model_alias="fixture",
                repetitions=1, cases=case_name)
            proxy = SimpleNamespace(
                settings=settings, wire_shapes=[], close=Mock(),
                model_identity={"id": "fixture", "model": "no-provider", "preset": None,
                                "base_url": "http://127.0.0.1:1", "endpoint_mode": None,
                                "credential_ref": None})

            def fake_process_run(*_a, **_kw):
                if on_process is not None:
                    on_process(args)
                return SimpleNamespace(stdout=stdout_text, stderr="", returncode=0)

            with patch.object(community_driver.sandbox, "self_test"), \
                    patch.object(community_driver.sandbox.shutil, "which", return_value=None), \
                    patch.object(community_driver.sandbox, "isolation_available", return_value=True), \
                    patch.object(community_driver.sandbox, "command", return_value=[str(binary)]), \
                    patch.object(community_driver, "ModelProxy", return_value=proxy), \
                    patch.object(community_driver.subprocess, "run", side_effect=fake_process_run), \
                    contextlib.redirect_stdout(io.StringIO()):
                community_driver.run(args)
            results_path = args.output / "results.jsonl"
            text = results_path.read_text(encoding="utf-8") if results_path.exists() else ""
            rows = suite.load_receipts(results_path) if text else []
            return rows, text, args

    def test_session_json_shape_tamper_writes_receipt_without_exception(self):
        report = {"status": "completed", "session_id": "sess-tamper",
                  "assistant_text": "ok", "tool_events": [], "usage": None}

        def tamper(args):
            for home in args.output.glob("trials/*/home"):
                (home / "sessions").mkdir(parents=True, exist_ok=True)
                (home / "sessions" / "sess-tamper.json").write_text("{}", encoding="utf-8")

        rows, _text, args = self._run_driver(json.dumps(report), on_process=tamper)
        self.assertEqual(len(rows), 2)
        for row in rows:
            self.assertFalse(row["passed"])
            self.assertFalse(row["checks"]["turn_trace_available"])
            self.assertTrue(row["dimensions"])
            for dimension in row["dimensions"].values():
                self.assertFalse(dimension["turn_trace_available"])

    @staticmethod
    def _write_session_with_tool(home, sid, tool_block, with_result=True):
        case_file = home.parent / "case.json"
        if not case_file.is_file():
            return
        case_data = json.loads(case_file.read_text(encoding="utf-8"))
        messages = []
        for index, prompt in enumerate(case_data["prompts"]):
            messages.append({"role": "user", "content": [{"type": "text", "text": prompt}]})
            if index == 0:
                messages.append({"role": "assistant", "content": [tool_block]})
                if with_result:
                    messages.append({"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": tool_block.get("id"),
                         "is_error": False, "content": "ok"}]})
        session_dir = home / "sessions"
        session_dir.mkdir(parents=True, exist_ok=True)
        (session_dir / f"{sid}.json").write_text(
            json.dumps({"messages": messages}), encoding="utf-8")

    def test_lone_surrogate_tool_name_session_still_writes_receipts(self):
        report = {"status": "completed", "session_id": "sess-sur",
                  "assistant_text": "ok", "tool_events": [], "usage": None}
        tool = {"type": "tool_use", "id": "t-sur", "name": "\ud800", "input": {}}

        def tamper(args):
            for home in args.output.glob("trials/*/home"):
                self._write_session_with_tool(home, "sess-sur", tool)

        rows, raw, _args = self._run_driver(json.dumps(report), on_process=tamper)
        self.assertEqual(len(rows), 2)
        self.assertIn("\ud800", rows[0]["tool_names"])
        self.assertNotIn("\ud800", raw)

    def test_deep_tool_input_session_does_not_crash_repair_loop(self):
        very_deep = "python datetime calendar"
        for _ in range(5000):
            very_deep = [very_deep]
        self.assertEqual(repair_cases.input_text({"command": very_deep}), "python datetime calendar")
        nested = "python datetime calendar"
        for _ in range(800):
            nested = [nested]
        report = {"status": "completed", "session_id": "sess-deep-input",
                  "assistant_text": repair_cases.NEXT_MONDAY, "tool_events": [], "usage": None}
        tool = {"type": "tool_use", "id": "t-deep", "name": "bash",
                "input": {"command": nested}}

        def tamper(args):
            for home in args.output.glob("trials/*/home"):
                self._write_session_with_tool(home, "sess-deep-input", tool)

        self.assertEqual(repair_cases.input_text({"a": ["x", 1, {"b": "y"}], "c": "z"}), "x  y z")
        with patch.object(community_driver, "cases", repair_cases):
            rows, _raw, _args = self._run_driver(
                json.dumps(report), on_process=tamper, case_name="absolute_requested")
        self.assertEqual(len(rows), 2)

    def test_poisoned_timing_lines_cannot_brick_resume_or_crash_usage_sum(self):
        report = {"status": "completed", "session_id": "sess-metric",
                  "assistant_text": "ok", "tool_events": [], "usage": None}

        def poison_timing(args):
            for home in args.output.glob("trials/*/home"):
                timing_dir = home / "sessions" / "sess-metric"
                timing_dir.mkdir(parents=True, exist_ok=True)
                lines = [
                    json.dumps({"event": "user_start"}),
                    '{"event":"model_request_metric","input_tokens":1e400,"output_tokens":7}',
                    json.dumps({"event": "model_request_metric", "input_tokens": 10, "output_tokens": "abc"}),
                    json.dumps({"event": "model_request_metric", "input_tokens": 6, "output_tokens": 4}),
                ]
                (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n")

        rows, text, _args = self._run_driver(json.dumps(report), on_process=poison_timing)
        self.assertEqual(len(rows), 2)
        self.assertNotIn("Infinity", text)
        self.assertNotIn("NaN", text)
        for row in rows:
            self.assertEqual(len(row["model_requests"]), 1)
            self.assertEqual(row["model_requests"][0]["input_tokens"], 6)

    def test_deep_report_sanitize_recursion_writes_host_error_receipts(self):
        raw_report = (
            '{"status":"completed","session_id":"s1","assistant_text":"ok",'
            '"tool_events":[],"extra":' + "[" * 1500 + "]" * 1500 + "}"
        )
        rows, _text, _args = self._run_driver(raw_report)
        self.assertEqual(len(rows), 2)
        for row in rows:
            self.assertEqual(row["status"], "host_error")


class ProxyDrainFollowupTests(unittest.TestCase):
    def _proxy(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model", "base_url": "http://127.0.0.1:9/v1"}]}}))
            with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                return proxy_module.ModelProxy(Path("unused"), home, "fixture")

    def test_overload_drain_does_not_stall_accept_loop(self):
        proxy = self._proxy()
        sockets = []
        try:
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                self.assertTrue(proxy.server._handler_slots.acquire(blocking=False))
            port = proxy.server.server_port
            stop = threading.Event()
            results = []
            results_lock = threading.Lock()
            start = time.monotonic()

            def client():
                try:
                    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
                    with results_lock:
                        sockets.append(sock)
                    sock.settimeout(0.03)
                    sock.sendall(b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\n"
                                 b"Content-Length: 1000000\r\n\r\n")
                    data = b""
                    reported = False
                    last_trickle = time.monotonic()
                    # Keep socket open and trickling until stop: a server draining
                    # rejected sockets on the accept loop stays stuck on us.
                    while not stop.is_set():
                        now = time.monotonic()
                        if now - last_trickle >= 0.02:
                            try:
                                sock.sendall(b"x")
                            except OSError:
                                return
                            last_trickle = now
                        try:
                            chunk = sock.recv(4096)
                            if not chunk:
                                return
                            data += chunk
                            if not reported and b"HTTP/1.1 503" in data:
                                with results_lock:
                                    results.append(time.monotonic() - start)
                                reported = True
                        except socket.timeout:
                            continue
                        except OSError:
                            return
                except OSError:
                    pass

            threads = [threading.Thread(target=client, daemon=True) for _ in range(24)]
            for thread in threads:
                thread.start()
                time.sleep(0.01)
            deadline = time.monotonic() + 3.0
            while time.monotonic() < deadline:
                with results_lock:
                    count = len(results)
                if count == 24:
                    break
                time.sleep(0.05)
            elapsed = time.monotonic() - start
            stop.set()
            with results_lock:
                received = len(results)
                max_seen = max(results) if results else 0.0
            self.assertEqual(received, 24,
                             f"expected 24 clean 503 responses without accept-loop serialization, got {received} in {elapsed:.2f}s")
            self.assertLess(max_seen, 2.5)
        finally:
            for sock in sockets:
                sock.close()
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                try:
                    proxy.server._handler_slots.release()
                except ValueError:
                    break
            proxy.close()

    def test_large_413_rejection_reaches_http_client_cleanly(self):
        import http.client as _http
        proxy = self._proxy()
        try:
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            body = b"x" * (33 * 1024 * 1024)
            conn = _http.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=5)
            try:
                conn.request("POST", "/v1/chat/completions", body=body, headers={
                    "Authorization": "Bearer " + capability,
                    "Content-Type": "application/json"})
                resp = conn.getresponse()
                self.assertEqual(resp.status, 413)
                resp.read()
            finally:
                conn.close()
        finally:
            proxy.close()

    def test_idle_keepalive_uses_idle_timeout_not_header_deadline(self):
        proxy = self._proxy()
        port = proxy.server.server_port
        cap = proxy.settings["advanced"]["saved_models"][0]["api_key"]

        class _Resp:
            code = 200
            headers = {}

            def __enter__(self):
                return self

            def __exit__(self, *_args):
                return False

            def read1(self, _size=-1):
                if getattr(self, "_done", False):
                    return b""
                self._done = True
                return b'{"ok":true}'

            def read(self, _size=-1):
                return self.read1(_size)

        opener = SimpleNamespace(open=lambda *_a, **_k: _Resp())
        try:
            with patch.object(proxy_module, "HEADER_READ_DEADLINE_SECONDS", 0.2), \
                    patch.object(proxy_module, "IDLE_KEEPALIVE_TIMEOUT_SECONDS", 2.0), \
                    patch.object(proxy_module, "build_opener", return_value=opener):
                # Brand-new socket that never sends bytes still times out fast.
                raw = socket.create_connection(("127.0.0.1", port), timeout=3)
                try:
                    started = time.monotonic()
                    self.assertEqual(raw.recv(1), b"")
                    self.assertLess(time.monotonic() - started, 1.2)
                finally:
                    raw.close()

                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                try:
                    for _ in range(2):
                        conn.request("POST", "/v1/chat/completions", body=b'{"model":"m"}',
                                     headers={"Authorization": "Bearer " + cap,
                                              "Content-Type": "application/json"})
                        resp = conn.getresponse()
                        self.assertEqual(resp.status, 200)
                        self.assertEqual(resp.read(), b'{"ok":true}')
                        time.sleep(0.5)  # > 0.2s header budget, < 2.0s idle budget
                finally:
                    conn.close()
        finally:
            proxy.close()

    def test_stdlib_414_431_501_rejections_drain_large_bodies(self):
        proxy = self._proxy()
        port = proxy.server.server_port
        body = b"x" * (4 * 1024 * 1024)
        try:
            for method, path, headers, expected in (
                ("PUT", "/v1/chat/completions", {}, 501),
                ("POST", "/" + "a" * 70000, {}, 414),
                ("POST", "/v1/chat/completions", {"X-Pad": "h" * 70000}, 431),
            ):
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                try:
                    conn.request(method, path, body=body, headers=headers)
                    resp = conn.getresponse()
                    self.assertEqual(resp.status, expected)
                    self.assertTrue(resp.read())
                finally:
                    conn.close()
        finally:
            proxy.close()

    def test_overload_fallback_with_busy_drainers_still_delivers_503(self):
        proxy = self._proxy()
        slots = proxy.server._handler_slots
        drainers = proxy.server._overload_drainers
        for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
            self.assertTrue(slots.acquire(blocking=False))
        for _ in range(proxy_module.MAX_OVERLOAD_DRAIN_WORKERS):
            self.assertTrue(drainers.acquire(blocking=False))
        statuses = []
        errors = []

        def client():
            conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=5)
            try:
                conn.request("POST", "/v1/chat/completions", body=b"x" * (256 * 1024))
                resp = conn.getresponse()
                resp.read()
                statuses.append(resp.status)
            except Exception as error:  # noqa: BLE001 - collected and asserted below
                errors.append(error)
            finally:
                conn.close()

        try:
            threads = [threading.Thread(target=client) for _ in range(12)]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join(timeout=10)
            self.assertEqual(errors, [])
            self.assertEqual(statuses, [503] * 12)
        finally:
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                slots.release()
            for _ in range(proxy_module.MAX_OVERLOAD_DRAIN_WORKERS):
                drainers.release()
            proxy.close()


class StrictReaderFollowupTests(unittest.TestCase):
    def test_run_id_types_and_manifest_binding_strict(self):
        apply_mod = load_module("followup_apply_adjudication", "apply-prompt-adjudication.py")
        cal_mod = load_module("followup_retest_cal", "prompt_eval_retest_calibration.py")
        fields = set(cal_mod.KEY_FIELDS) | {"model_id", "repetition", "scenario", "turn"}
        base = {field: "v" for field in fields}
        base["repetition"] = 0
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rows.jsonl"
            for bad_run in (True, 1, []):
                row = dict(base, run_id=bad_run)
                path.write_text(json.dumps(row) + "\n", encoding="utf-8")
                with self.assertRaises(ValueError):
                    cal_mod.read_rows(path)
            for bad_run in (True, 1, []):
                row = dict(base, run_id=bad_run)
                path.write_text(json.dumps(row) + "\n", encoding="utf-8")
                with self.assertRaises(ValueError):
                    apply_mod.read_jsonl_named(path)
            valid = dict(base, run_id="run-ok")
            path.write_text(json.dumps(valid) + "\n", encoding="utf-8")
            self.assertEqual(len(cal_mod.read_rows(path)), 1)
            self.assertEqual(len(apply_mod.read_jsonl_named(path)), 1)

            manifest_dir = Path(directory)
            (manifest_dir / "manifest.json").write_text(json.dumps({"run_id": []}), encoding="utf-8")
            with self.assertRaises(SystemExit):
                cal_mod.verify_manifest_binding([manifest_dir / "rows.jsonl"], {"run-ok"})

    def test_audit_rejects_non_dict_or_non_bool_checks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = dict(model_id="m1", repetition=0, scenario="consult", turn=0, passed=False,
                       tool_calls=0, failed_tools=0, tool_names=[], checks="xy", usage=None,
                       model_requests=[])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:1: receipt row checks"):
                audit.audit(root)

    def test_trial_file_text_preserves_universal_newline_semantics(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_bytes(b"one\r\ntwo\rthree\n")
            self.assertEqual(sandbox.trial_file_text(root, "notes.txt"), "one\ntwo\nthree\n")


if __name__ == "__main__":
    unittest.main()
