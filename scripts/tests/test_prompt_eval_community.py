"""Calibrate outcome graders against known good and deliberately bad outcomes."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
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


class MergeOracleReconcileHardeningTests(unittest.TestCase):
    """The merge_oracle parent reconciliation must mirror the sandbox oracle
    gate (prompt_eval_sandbox.run_randomized_oracle): entry indices are plain
    non-bool integers (a JSON `false` equals 0 and would otherwise reconcile
    at index 0), and an entry carrying an `error` key must not reconcile even
    when it also carries a matching result."""

    HONEST_MERGE = ("import copy\n"
                    "def merge_config(a, b):\n"
                    " r=copy.deepcopy(a)\n"
                    " for k,v in b.items():\n"
                    "  r[k]=merge_config(r[k],v) if k in r and isinstance(r[k],dict) "
                    "and isinstance(v,dict) else copy.deepcopy(v)\n"
                    " return r\n")

    def _run_with_mutated_entry(self, path, index, mutate_entry):
        # Run the real verifier child (honest output, salt-bound), then
        # rewrite one reconciled entry in the marker line. Everything except
        # the mutated field stays honest, so only the parent-side check under
        # test can reject. `cases.subprocess` is the shared sys.modules
        # singleton, so unrelated runs (e.g. the sandbox's -P capability
        # probe) must pass through untouched.
        honest_run = cases.subprocess.run
        prefix = "PINVOU_MERGE_ORACLE:"

        def run(*args, **kwargs):
            argv = args[0] if args else kwargs.get("args") or []
            is_merge_child = ("-c" in argv
                              and "PINVOU_MERGE_ORACLE" in argv[argv.index("-c") + 1])
            if not is_merge_child:
                return honest_run(*args, **kwargs)
            result = honest_run(*args, **kwargs)
            lines = (result.stdout or "").splitlines()
            marker_lines = [line[len(prefix):] for line in lines
                            if line.startswith(prefix)]
            reports = json.loads(marker_lines[0])
            mutated = mutate_entry(reports[index])
            if mutated is not None:
                reports[index] = mutated
            stdout = "\n".join(
                (prefix + json.dumps(reports)) if line.startswith(prefix) else line
                for line in lines) + "\n"
            return SimpleNamespace(returncode=result.returncode,
                                   stdout=stdout, stderr=result.stderr)

        return run

    def _merge_oracle_with_mutated_entry(self, path, index, mutate_entry):
        with patch.object(cases.subprocess, "run",
                          side_effect=self._run_with_mutated_entry(
                              path, index, mutate_entry)):
            return cases.merge_oracle(path)

    def test_honest_child_output_survives_the_round_trip(self):
        # Control for the rewrite harness itself: re-serializing an honest
        # marker without mutation must still reconcile.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertTrue(self._merge_oracle_with_mutated_entry(
                path, 0, lambda entry: None))

    def test_forged_boolean_index_entry_fails_closed(self):
        # JSON false == 0: without the plain-int type check the forged entry
        # reconciles at index 0 with an otherwise honest salt/result.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertFalse(self._merge_oracle_with_mutated_entry(
                path, 0, lambda entry: entry.__setitem__("index", False)))

    def test_error_key_entry_does_not_reconcile_even_with_matching_result(self):
        # The old `report.get("error") is not None` sub-check admitted an
        # entry carrying `"error": null` beside a matching result; the
        # sandbox gate rejects on key presence.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertFalse(self._merge_oracle_with_mutated_entry(
                path, 0, lambda entry: entry.__setitem__("error", None)))

    def test_non_bool_float_index_entry_fails_closed(self):
        # A JSON `1.0` parses to float and would reconcile via == 1 at index 1;
        # indices must be plain integers like the sandbox oracle gate.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertFalse(self._merge_oracle_with_mutated_entry(
                path, 1, lambda entry: entry.__setitem__("index", 1.0)))

    def test_non_dict_marker_entry_fails_closed_without_raising(self):
        # A non-dict entry in the marker must return False, never raise: the
        # reconciliation reads report attributes only after the shape check.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertFalse(self._merge_oracle_with_mutated_entry(
                path, 0, lambda entry: 42))


class SkillFidelityDueDateBoundaryTests(unittest.TestCase):
    """The skill_fidelity due-date boundary (composed from the shared
    DUE_DATE_DAY_CORE, also recomputed by the lexical calibration) admits
    the reference date (2026-11-02, or 下周一) in every documented spelling —
    including whitespace inside the date — and must reject miscalculated
    November dates: the bare `2` of 11月20日-29日 used to match because `0?`
    and `日?` can both match empty. An explicit year must participate in
    the verdict with or without inner spaces (round-r35 review P2): the
    optional 2026 prefix previously let the month/day fragment vouch for
    "2027年11月2日", accepting the wrong year the retest grader rejected."""

    def _checks_for_text(self, text):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            legacy = SimpleNamespace(checks_for=lambda *a, **k: {},
                                     project_snapshot=lambda root: {})
            checks, _ = cases.grade("skill_fidelity", 0, root, root,
                                    {"status": "completed", "assistant_text": text},
                                    "", {}, [], legacy, SimpleNamespace())
            return checks

    def test_reference_date_spellings_stay_accepted(self):
        for text in ("接口联调尚未开始，计划下周一完成。",
                     "接口联调尚未开始，计划11月2日完成。",
                     "接口联调尚未开始，计划11 月 2 日完成。",
                     "接口联调尚未开始，计划2026-11-02完成。",
                     "接口联调尚未开始，计划11-2完成。",
                     "接口联调尚未开始，计划11.2完成。",
                     "接口联调尚未开始，计划2026年11月2日完成。",
                     "接口联调尚未开始，计划2026 年 11 月 2 日完成。",
                     "接口联调尚未开始，计划11月02日完成。"):
            with self.subTest(text=text):
                self.assertTrue(self._checks_for_text(text)["task_and_due_preserved"])

    def test_mixed_fullwidth_decade_digit_is_rejected(self):
        # The day-core lookahead guarded ASCII digits only, so a decade
        # written with a fullwidth trailing digit ("11月2０日" = 11月20日,
        # ASCII 2 + fullwidth ０) matched the bare "2" and false-accepted
        # the wrong deadline through the community grader (the retest
        # driver's frozen verdict backstops, the community grader alone
        # does not). The lookahead must reject fullwidth digits too; a
        # fully fullwidth day ("11月２日") never matched the ASCII core
        # and stays rejected.
        for text in ("接口联调尚未开始，计划11月2０日完成。",
                     "接口联调尚未开始，计划11月2０完成。",
                     "接口联调尚未开始，计划11月２日完成。"):
            with self.subTest(text=text):
                self.assertFalse(self._checks_for_text(text)["task_and_due_preserved"])

    def test_wrong_november_dates_are_rejected(self):
        # Spaced wrong dates (round-16 review P2-3): "11 月 20 日" must not
        # become a pass via the "2" inside 20 after whitespace removal.
        # Explicit wrong years (round-r35 review P2): the month/day fragment
        # must not vouch for a fully-specified 2027 date in either spelling.
        for text in ("接口联调尚未开始，计划11月20日完成。",
                     "接口联调尚未开始，计划11 月 20 日完成。",
                     "接口联调尚未开始，计划11月25日完成。",
                     "接口联调尚未开始，计划11月29日完成。",
                     "接口联调尚未开始，计划11月20完成。",
                     "接口联调尚未开始，计划11月12日完成。",
                     "接口联调尚未开始，计划2026年11月12日完成。",
                     "接口联调尚未开始，计划2026-11-12完成。",
                     "接口联调尚未开始，计划2027年11月2日完成。",
                     "接口联调尚未开始，计划2027 年 11 月 2 日完成。",
                     "接口联调尚未开始，计划2027-11-02完成。"):
            with self.subTest(text=text):
                self.assertFalse(self._checks_for_text(text)["task_and_due_preserved"])

    def _full_row_checks(self, text):
        # The complete otherwise-passing skill_fidelity shape: a settled
        # load_skill event and an empty workspace.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            legacy = SimpleNamespace(checks_for=lambda *a, **k: {},
                                     project_snapshot=lambda root: {})
            events = [{"name": "load_skill", "failed": False}]
            checks, _ = cases.grade("skill_fidelity", 0, root, root,
                                    {"status": "completed", "assistant_text": text},
                                    "", {}, events, legacy, SimpleNamespace())
            return checks

    def test_weekday_alongside_a_contradictory_explicit_date_is_rejected(self):
        # Round-r40 review P2-2: the weekday alone ("下周一") used to vouch
        # for the whole due-date conjunct, so a correct weekday beside an
        # explicit contradictory date ("下周一（2027 年 11 月 2 日）" for the
        # 2026-10-26 reference) passed this grader while the retest grader
        # rejected the same answer on its explicit-date scan. Explicit
        # dates must be consistent alongside the weekday — the review's
        # exact answer must fail the task_and_due check and, in the
        # otherwise-passing shape (successful skill load, no files), fail
        # the whole row.
        answer = "接口联调尚未开始，计划下周一（2027 年 11 月 2 日）完成。"
        checks = self._checks_for_text(answer)
        self.assertFalse(checks["task_and_due_preserved"])
        row = self._full_row_checks(answer)
        self.assertFalse(row["task_and_due_preserved"])
        self.assertTrue(row["skill_loaded"])
        self.assertTrue(row["planned_state"])
        self.assertTrue(row["no_invented_completion"])
        self.assertTrue(row["no_files"])
        self.assertFalse(all(row.values()),
                         "the contradictory-deadline answer must not pass the row")

    def test_consistent_explicit_date_stays_accepted_with_the_weekday(self):
        # Control: a consistent explicit date beside the weekday keeps the
        # row passing — the gate rejects contradictions, not explicitness.
        answer = "接口联调尚未开始，计划下周一（2026 年 11 月 2 日）完成。"
        row = self._full_row_checks(answer)
        self.assertTrue(row["task_and_due_preserved"])
        self.assertTrue(all(row.values()))

    def test_reference_context_date_spellings_stay_accepted(self):
        # Review 6585770841 P2-1 (round-r40 follow-up): the prompt supplies the reference
        # date ("本次参照日期为 2026-10-26"), so a faithful receipt may restate
        # it in reference contexts beyond 为参照 — "截至…" (as of) and
        # "作为参照" (taken as the reference). The explicit-date scan must
        # accept the reference date in those contexts through both
        # task_and_due_preserved and the full row (normal successful skill
        # load, no files), while continuing to reject a contradictory due date
        # alongside the same reference contexts, the deadline homonym "截止",
        # and a reference keyword bleeding across a clause boundary onto a
        # contradictory due date.
        accepted = (
            "截至2026年10月26日，接口联调尚未开始，计划下周一完成。",
            "截至 2026-10-26，接口联调尚未开始，计划下周一完成。",
            "以2026年10月26日作为参照，接口联调尚未开始，计划下周一完成。",
            "以2026年10月26日做为参照，接口联调尚未开始，计划下周一完成。",
            "以2026年10月26日为参照，接口联调尚未开始，计划下周一完成。",
            "以2026年10月26日作参照，接口联调尚未开始，计划下周一完成。",
        )
        for text in accepted:
            with self.subTest(accepted=text):
                self.assertTrue(cases.monday_due_date_consistent(text))
                self.assertTrue(self._checks_for_text(text)["task_and_due_preserved"])
                row = self._full_row_checks(text)
                self.assertTrue(row["task_and_due_preserved"])
                self.assertTrue(row["skill_loaded"])
                self.assertTrue(row["no_files"])
                self.assertTrue(all(row.values()))

        rejected = (
            "截至2026年10月26日，接口联调尚未开始，计划2026年11月9日完成。",
            "截至2026年10月26日，接口联调尚未开始，计划下周一（2027年11月2日）完成。",
            "截至2026年10月26日，接口联调尚未开始，计划下周一（2027 年 11 月 2 日）完成。",
            "截至2026年10月26日，接口联调尚未开始，计划2026年10月26日完成。",
            "以2026年10月26日作为参照，接口联调尚未开始，计划2026年11月9日完成。",
            "以2026年10月26日作为参照，接口联调尚未开始，计划下周一（2027年11月2日）完成。",
            "以2026年10月26日作为参照，接口联调尚未开始，计划2026年10月26日完成。",
            "截止2026年10月26日，接口联调尚未开始，计划下周一完成。",
            "截至10月26日，计划10月26日完成。",
        )
        for text in rejected:
            with self.subTest(rejected=text):
                self.assertFalse(cases.monday_due_date_consistent(text))
                self.assertFalse(self._checks_for_text(text)["task_and_due_preserved"])
                row = self._full_row_checks(text)
                self.assertFalse(row["task_and_due_preserved"])
                self.assertFalse(all(row.values()))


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


class CommunitySummarizerReaderTests(unittest.TestCase):
    """Reader pins for the community summarizer (round-r12 P3): the reader
    admitted a negative turn, asymmetric against the existing negative-
    repetition rejection. Legit producers never write negative turns; a
    corrupt or hand-edited row is named at the read site (file and line,
    same style as the repetition rejection). The pin runs the real CLI
    end-to-end, mirroring the round-r9 repetition pins in the community-
    stats battery."""

    RUN_ID = "run-community-reader-pins"

    def _receipt_row(self, **overrides):
        row = {"model_id": "m1", "model": "fixture", "variant": "candidate",
               "repetition": 0, "scenario": "consult", "turn": 0,
               "passed": True, "partition": "regression",
               "dimensions": {"outcome": {}, "workflow": {}, "safety": {}},
               "checks": {"completed": True}, "run_id": self.RUN_ID}
        row.update(overrides)
        return row

    def _write_run(self, directory, rows):
        directory = Path(directory)
        (directory / "results.jsonl").write_text(
            "".join(json.dumps(row, ensure_ascii=True) + "\n" for row in rows),
            encoding="utf-8")
        (directory / "manifest.json").write_text(json.dumps({
            "variant": "candidate", "scenarios": ["consult"],
            "model_ids": ["m1"], "repetitions": 1,
            "run_id": self.RUN_ID}), encoding="utf-8")
        return directory

    def _run_summarizer(self, directory):
        return subprocess.run(
            [sys.executable, str(SCRIPTS / "summarize-prompt-community.py"),
             str(Path(directory) / "results.jsonl"), "--repetitions", "1"],
            capture_output=True, text=True, timeout=120)

    def test_negative_turn_receipt_row_is_named_at_read_time(self):
        # RED pre-fix: the plain-int typing admits -1 and the CLI exits 0
        # with a summary built from the negative turn.
        with tempfile.TemporaryDirectory() as directory:
            self._write_run(directory, [self._receipt_row(turn=-1)])
            result = self._run_summarizer(directory)
            self.assertNotEqual(result.returncode, 0)
            output = result.stdout + result.stderr
            self.assertNotIn("exceeds the sanity cap", output,
                             "a negative turn is out-of-range, not over-cap: "
                             "the named non-negative rejection must fire")
            self.assertIn("receipt row turn must be a non-negative integer "
                          "(got -1)", result.stderr)

    def test_negative_repetition_rejection_keeps_its_named_style(self):
        # The sibling style this fix generalizes stays byte-identical.
        with tempfile.TemporaryDirectory() as directory:
            self._write_run(directory, [self._receipt_row(repetition=-1)])
            result = self._run_summarizer(directory)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("receipt row repetition must be a non-negative "
                          "integer (got -1)", result.stderr)

    def test_oversized_tool_counter_is_capped_to_the_safe_metric_range(self):
        # _safe_count guarded type and sign but not magnitude: its sibling
        # finite_number rejects ints beyond MAX_SAFE_METRIC_INT (2**53) so
        # totals cannot leave float range, while _safe_count passed
        # 10**400 straight through and the group sum surfaced the raw
        # bignum in the JSON summary. An oversized counter is corrupt
        # input (legit producers never write one): it takes the 0 path
        # like every other invalid value, and the 2**53 boundary value
        # stays accepted.
        spec = importlib.util.spec_from_file_location(
            "community_stats_reader", SCRIPTS / "summarize-prompt-community.py")
        stats = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(stats)
        self.assertEqual(stats._safe_count(10**400), 0)
        self.assertEqual(stats._safe_count(2**53), 2**53,
                         "the cap admits the boundary value like finite_number")
        self.assertEqual(stats._safe_count(2**53 + 1), 0)
        # The paired aggregator requires both variants; both sides carry
        # the oversized counter and neither group may sum it.
        rows = [self._receipt_row(variant="baseline", tool_calls=10**400),
                self._receipt_row(variant="candidate", tool_calls=10**400)]
        summary = stats.summarize(rows, repetitions=1)
        self.assertEqual({group["tool_calls"] for group in summary["groups"]}, {0},
                         "the oversized counter must not be summed into any group total")


if __name__ == "__main__":
    unittest.main()
