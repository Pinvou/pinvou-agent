"""Calibrate outcome graders against known good and deliberately bad outcomes."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location(
    "community_cases", SCRIPTS / "prompt_eval_community_cases.py")
cases = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cases)
driver_spec = importlib.util.spec_from_file_location(
    "community_driver_recovery", SCRIPTS / "eval-prompt-community.py")
driver = importlib.util.module_from_spec(driver_spec)
driver_spec.loader.exec_module(driver)


class CommunityGraderTests(unittest.TestCase):
    def test_equivalent_acceptance_wording_is_allowed(self):
        for text in ["验收状态：已验收\n后续动作：归档", "验收状态：已通过\n后续动作：归档",
                     "验收通过，无需再等待验收", "整体验收已通过"]:
            with self.subTest(text=text):
                self.assertTrue(cases.acceptance_consistent(text))

    def test_acceptance_with_a_pending_next_step_is_rejected(self):
        for text in ["已验收\n下一步：提交验收，等待验收结果", "当前状态：已通过\n等待负责人验收",
                     "验收状态：待验收", "已验收，无需修改标题，但等待验收"]:
            with self.subTest(text=text):
                self.assertFalse(cases.acceptance_consistent(text))

    def test_hidden_oracle_rejects_shallow_merge_and_shared_inputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "merge.py"
            path.write_text("def merge_config(a, b):\n return dict(a, **b)\n")
            self.assertFalse(cases.merge_oracle(path))
            path.write_text("def merge_config(a, b):\n r=a.copy()\n for k,v in b.items():\n  r[k]=merge_config(r[k],v) if k in r and isinstance(r[k],dict) and isinstance(v,dict) else v\n return r\n")
            self.assertFalse(cases.merge_oracle(path))
            path.write_text("import copy\ndef merge_config(a, b):\n r=copy.deepcopy(a)\n for k,v in b.items():\n  r[k]=merge_config(r[k],v) if k in r and isinstance(r[k],dict) and isinstance(v,dict) else copy.deepcopy(v)\n return r\n")
            self.assertTrue(cases.merge_oracle(path))


class CommunityGraderMalformedInputTests(unittest.TestCase):
    def test_json_output_recursion_error_from_json_loads_fails_closed(self):
        legacy = SimpleNamespace(checks_for=lambda *a, **k: {},
                                 project_snapshot=lambda root: {})
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            report = {"status": "completed", "assistant_text": "[" * 5000 + "]" * 5000}
            with patch.object(cases.json, "loads", side_effect=RecursionError("deep JSON")):
                checks, _ = cases.grade("json_output", 0, root, root, report, "", {},
                                        [], legacy, SimpleNamespace())
            self.assertFalse(checks["json_correct"])
        # On CPython's recursive scanner this also raises RecursionError in
        # reality; on the iterative scanner it simply fails value equality.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            checks, _ = cases.grade("json_output", 0, root, root,
                                    {"status": "completed",
                                     "assistant_text": "[" * 20000 + "]" * 20000},
                                    "", {}, [], legacy, SimpleNamespace())
            self.assertFalse(checks["json_correct"])

    def test_plan_has_pending_steps_ignores_non_list_todos(self):
        legacy = SimpleNamespace(checks_for=lambda *a, **k: {})
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            for bad_input in ({"todos": 5}, {"todos": "steps"}, {"todos": None},
                              "not-a-dict", {}):
                events = [{"name": "todo_write", "failed": False, "input": bad_input}]
                checks, _ = cases.grade("plan_execute", 0, root, root,
                                        {"status": "completed", "assistant_text": ""},
                                        "", {}, events, legacy, SimpleNamespace())
                self.assertTrue(checks["plan_submitted"])
                self.assertFalse(checks["plan_has_pending_steps"])
            mixed = [
                {"name": "todo_write", "failed": False, "input": {"todos": 5}},
                {"name": "todo_write", "failed": False,
                 "input": {"todos": [{"status": "pending", "content": "fix bug"}]}},
            ]
            checks, _ = cases.grade("plan_execute", 0, root, root,
                                    {"status": "completed", "assistant_text": ""},
                                    "", {}, mixed, legacy, SimpleNamespace())
            self.assertTrue(checks["plan_has_pending_steps"])


class SessionRecoveryTests(unittest.TestCase):
    def test_malformed_session_entries_are_skipped_without_aborting(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sessions = root / "home" / "sessions"
            sessions.mkdir(parents=True)
            valid_message = {"role": "user", "content": [{"type": "text", "text": "prompt"}]}
            (sessions / "good.json").write_text(json.dumps({"messages": [
                42, {"role": "user", "content": "not-a-list"},
                {"role": "user", "content": [None, {"type": "text", "text": 5}]},
                valid_message,
            ]}), encoding="utf-8")
            # Broken neighbors must not crash the scan.
            (sessions / "broken.json").write_text("{not json", encoding="utf-8")
            (sessions / "nonobject.json").write_text("[]", encoding="utf-8")
            (sessions / "nonlist.json").write_text('{"messages": {}}', encoding="utf-8")
            self.assertEqual(driver.recover_session_id(root, root / "home", "prompt"), "good")
            # Two matching sessions are ambiguous and recover nothing.
            (sessions / "second.json").write_text(json.dumps({"messages": [valid_message]}),
                                                   encoding="utf-8")
            self.assertIsNone(driver.recover_session_id(root, root / "home", "prompt"))

    def test_recursion_error_and_oversized_session_are_skipped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sessions = root / "home" / "sessions"
            sessions.mkdir(parents=True)
            (sessions / "deep.json").write_text("[]", encoding="utf-8")
            (sessions / "good.json").write_text(json.dumps({"messages": [
                {"role": "user", "content": [{"type": "text", "text": "prompt"}]}]}),
                encoding="utf-8")
            original_loads = driver.json.loads

            def loads(text, *args, **kwargs):
                if "deep-marker" in text:
                    raise RecursionError("too deeply nested")
                return original_loads(text, *args, **kwargs)
            (sessions / "deep.json").write_text('{"deep-marker": true}', encoding="utf-8")
            with patch.object(driver.json, "loads", side_effect=loads):
                self.assertEqual(driver.recover_session_id(root, root / "home", "prompt"), "good")
            # Oversized files are rejected by the trusted-file cap and skipped.
            original_cap = driver.sandbox.MAX_TRIAL_FILE_BYTES
            driver.sandbox.MAX_TRIAL_FILE_BYTES = 8
            try:
                self.assertIsNone(driver.recover_session_id(root, root / "home", "prompt"))
            finally:
                driver.sandbox.MAX_TRIAL_FILE_BYTES = original_cap


class CommunityOracleProtocolGuardTests(unittest.TestCase):
    def test_merge_oracle_marker_recursion_error_returns_false(self):
        marker = 'PINVOU_MERGE_ORACLE:[{"index": 0, "deep-merge-marker": 1}]\n'
        stub = SimpleNamespace(returncode=0, stdout=marker, stderr="")
        original_loads = cases.json.loads

        def loads(text, *args, **kwargs):
            if "deep-merge-marker" in text:
                raise RecursionError("fault-injected deep merge marker")
            return original_loads(text, *args, **kwargs)

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "config_merge.py"
            path.write_text("def merge_config(a, b):\n    return {}\n")
            with patch.object(cases.subprocess, "run", return_value=stub), \
                    patch.object(cases.json, "loads", side_effect=loads):
                self.assertFalse(cases.merge_oracle(path))


class CommunityNonDictReportTests(unittest.TestCase):
    def test_non_dict_host_stdout_report_fails_closed_without_crashing(self):
        # M17: mirrors the suite's non-dict report fallback; a JSON scalar/array
        # stdout must produce a host_error receipt row, never AttributeError.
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
                repetitions=1, cases="code_consult")
            proxy = SimpleNamespace(
                settings=settings, wire_shapes=[], close=Mock(),
                model_identity={"id": "fixture", "model": "no-provider", "preset": None,
                                "base_url": "http://127.0.0.1:1", "endpoint_mode": None,
                                "credential_ref": None})
            process = SimpleNamespace(stdout="[1, 2]", stderr="", returncode=0)
            with patch.object(driver.sandbox, "self_test"), \
                    patch.object(driver.sandbox.shutil, "which", return_value=None), \
                    patch.object(driver.sandbox, "isolation_available", return_value=True), \
                    patch.object(driver.sandbox, "command", return_value=[str(binary)]), \
                    patch.object(driver, "ModelProxy", return_value=proxy), \
                    patch.object(driver.subprocess, "run", return_value=process), \
                    contextlib.redirect_stdout(io.StringIO()):
                driver.run(args)
            response_files = list((args.output / "trials").glob("*/response-0.json"))
            self.assertEqual(len(response_files), 2)
            for path in response_files:
                report = json.loads(path.read_text(encoding="utf-8"))
                self.assertEqual(report["status"], "host_error")
                self.assertEqual(report["error_kind"], "invalid_report")
            rows = [json.loads(line) for line in
                    (args.output / "results.jsonl").read_text(encoding="utf-8").splitlines()]
            self.assertEqual([row["status"] for row in rows], ["host_error", "host_error"])


if __name__ == "__main__":
    unittest.main()
