"""Calibrate outcome graders against known good and deliberately bad outcomes."""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch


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
sys.modules["prompt_eval_community_cases"].subprocess = cases.subprocess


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


if __name__ == "__main__":
    unittest.main()
