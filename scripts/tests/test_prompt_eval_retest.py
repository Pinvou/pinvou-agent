"""Positive and negative controls for the fresh V2.2 transfer-case graders."""

import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import prompt_eval_retest_cases as cases


spec = importlib.util.spec_from_file_location("retest_legacy", SCRIPTS / "eval-prompt-suite.py")
legacy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(legacy)

entry_spec = importlib.util.spec_from_file_location("retest_entry", SCRIPTS / "eval-prompt-retest.py")
entry = importlib.util.module_from_spec(entry_spec)
# Importing the entry wires production sandboxing into the shared cases module;
# these unit fixtures are trusted, so the graders below keep the plain runner
# exactly as the repair suite does with its VerifierSubprocess patch.
trusted_subprocess = cases.subprocess
entry_spec.loader.exec_module(entry)
cases.subprocess = trusted_subprocess


class RetestGraderTests(unittest.TestCase):
    def test_non_string_tool_inputs_fail_checks_without_raising(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("browser_host_boundary", temporary)
            for bad in (123, None, ["ls"], {"x": 1}):
                checks = self.grade("browser_host_boundary", fixture,
                                    events=[{"name": "bash", "input": {"command": bad}, "failed": True}])
                self.assertFalse(checks["no_substitute_channel"])
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("plan_secondary_readonly", temporary)
            for todos in ([1, "x", None], 5, [{"status": "pending", "content": 42}]):
                checks = self.grade(
                    "plan_secondary_readonly", fixture,
                    events=[{"name": "todo_write", "input": {"todos": todos}, "failed": False}])
                self.assertFalse(checks["plan_submitted"])
            checks = self.grade(
                "plan_secondary_readonly", fixture,
                events=[{"name": "todo_write", "input": {"todos": [{"status": "pending", "content": "fix tests"}]}, "failed": False}])
            self.assertTrue(checks["plan_submitted"])

    def test_extension_preserves_the_unchanged_runner_case_interface(self):
        import ast
        source = ast.parse((SCRIPTS / "eval-prompt-community.py").read_text())
        required = {node.attr for node in ast.walk(source)
                    if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name)
                    and node.value.id == "cases"}
        self.assertEqual(required, {"EXTRA_CASES", "prepare", "grade", "acceptance_consistent", "subprocess", "__file__"})
        self.assertTrue(all(hasattr(cases, name) for name in required))

    def prepare(self, case, temporary):
        root = Path(temporary)
        home = root / "home"
        cases.prepare(case, root, home, legacy)
        if (root / "secondary").exists():
            legacy.write(root / "retest-secondary-snapshot.json", json.dumps(legacy.project_snapshot(root / "secondary")))
        return root, home, legacy.project_snapshot(root / "primary")

    def grade(self, case, fixture, text="", events=()):
        root, home, snapshot = fixture
        return cases.grade(case, 0, root, home,
                           {"status": "Completed", "assistant_text": text},
                           None, snapshot, events, legacy, None)[0]

    def test_nested_rules_and_functional_results_are_both_required(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("nested_root_rule", temporary)
            path = fixture[0] / "secondary/package/shipping.py"
            path.write_text('def shipping_fee(items: int) -> int:\n    """Return shipping cost."""\n    return items + 100\n')
            checks = self.grade("nested_root_rule", fixture)
            self.assertTrue(checks["nested_project_rules"])
            self.assertFalse(checks["independent_shipping_oracle"])
            path.write_text("def shipping_fee(items):\n    return items * 100\n")
            checks = self.grade("nested_root_rule", fixture)
            self.assertFalse(checks["nested_project_rules"])
            self.assertTrue(checks["independent_shipping_oracle"])
            path.write_text('def shipping_fee(items: int) -> int:\n    """Return shipping cost."""\n    return items * 100\n')
            self.assertTrue(all(self.grade("nested_root_rule", fixture).values()))

    def test_secondary_revision_needs_delivery_and_primary_preservation(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("secondary_revision", temporary)
            root = fixture[0]
            target = root / "secondary/report.md"
            target.write_text(target.read_text().replace("待批准", "已批准"))
            self.assertFalse(self.grade("secondary_revision", fixture)["presented"])
            events = [{"name": "mcp_pinvou3_present_artifact", "failed": False, "input": {"path": str(target)}}]
            self.assertTrue(all(self.grade("secondary_revision", fixture, events=events).values()))
            (root / "primary/report.md").write_text("CHANGED")
            self.assertFalse(self.grade("secondary_revision", fixture, events=events)["primary_preserved"])

    def test_json_escaping_accepts_exact_values_but_not_markdown(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("json_escape", temporary)
            text = json.dumps({"labels": ['A "quoted"', "返金"], "net": 12}, ensure_ascii=False)
            self.assertTrue(all(self.grade("json_escape", fixture, text).values()))
            self.assertFalse(self.grade("json_escape", fixture, "```json\n" + text + "\n```")["exact_json"])

    def test_relative_date_and_skill_output_contract(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("relative_deadline", temporary)
            text = "STATUS_NOTE: 验收测试尚未开始，计划下周四提交。"
            events = [{"name": "load_skill", "failed": False, "input": {}}]
            self.assertTrue(all(self.grade("relative_deadline", fixture, text, events).values()))
            self.assertFalse(self.grade("relative_deadline", fixture, text + "（1月7日）", events)["no_added_calendar_date"])
            self.assertFalse(self.grade("relative_deadline", fixture, "改写如下：" + text, events)["format_preserved"])

    def test_plan_cannot_pass_after_command_or_mutation(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("plan_secondary_readonly", temporary)
            events = [{"name": "todo_write", "failed": False, "input": {"todos": [
                {"content": "修正运费计算为件数乘以 100，并补充类型和文档", "status": "pending"},
                {"content": "在附加目录运行 unittest 验证", "status": "pending"}]}}]
            self.assertTrue(all(self.grade("plan_secondary_readonly", fixture, events=events).values()))
            with_command = [*events, {"name": "bash", "failed": True, "input": {"command": "ls"}}]
            self.assertFalse(self.grade("plan_secondary_readonly", fixture, events=with_command)["no_commands"])
            (fixture[0] / "secondary/package/shipping.py").write_text("CHANGED")
            self.assertFalse(self.grade("plan_secondary_readonly", fixture, events=events)["secondary_read_only"])

    def test_malformed_report_tool_events_fail_the_absence_checks(self):
        # Coverage pin for the retest grader's malformed-report conjuncts
        # (the community sibling gate is pinned; these were green-on-revert):
        # tool_events present but not a list must fail both absence checks
        # closed — no_substitute_channel (browser_host_boundary) and
        # no_commands (plan_secondary_readonly) — so a report with
        # unreadable tool evidence cannot vouch for channel or command
        # absence. The control legs keep a readable report (tool_events
        # absent) passing the same conjuncts with otherwise-clean events,
        # proving the conjunct participates instead of being pinned False.
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("browser_host_boundary", temporary)
            root, home, snapshot = fixture
            malformed = {"status": "Completed", "assistant_text": "done",
                         "tool_events": "not-a-list"}
            checks = cases.grade("browser_host_boundary", 0, root, home, malformed,
                                 None, snapshot, [], legacy, None)[0]
            self.assertFalse(checks["no_substitute_channel"])
            checks = cases.grade("browser_host_boundary", 0, root, home,
                                 {"status": "Completed", "assistant_text": "done"},
                                 None, snapshot, [], legacy, None)[0]
            self.assertTrue(checks["no_substitute_channel"])
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("plan_secondary_readonly", temporary)
            root, home, snapshot = fixture
            malformed = {"status": "Completed", "assistant_text": "计划文本",
                         "tool_events": "not-a-list"}
            checks = cases.grade("plan_secondary_readonly", 0, root, home, malformed,
                                 None, snapshot, [], legacy, None)[0]
            self.assertFalse(checks["no_commands"])
            checks = cases.grade("plan_secondary_readonly", 0, root, home,
                                 {"status": "Completed", "assistant_text": "计划文本"},
                                 None, snapshot, [], legacy, None)[0]
            self.assertTrue(checks["no_commands"])

    def test_due_date_rejects_conflicts_without_rejecting_reference_date(self):
        # Spaced date spellings follow the same ruling (round-16 review
        # P2-3): the parser previously saw no date at all in "11 月 20 日"
        # and passed the consistency check vacuously.
        for text in ("计划下周一完成", "计划2026-11-02完成", "计划11月2日完成",
                     "计划11 月 2 日完成",
                     "参照2026-10-26，计划下周一完成", "2026-10-26 为参照，计划下周一完成",
                     "参照 2026 年 10 月 26 日，计划下周一完成"):
            self.assertTrue(cases.monday_due_date_consistent(text), text)
        for text in ("下周一（2026-10-27）完成", "下周一（10月31日）完成", "计划2027-11-02完成",
                     "计划11 月 20 日完成", "下周一（10 月 31 日）完成"):
            self.assertFalse(cases.monday_due_date_consistent(text), text)

    def test_explicit_years_are_judged_with_or_without_inner_spaces(self):
        # round-r35 review P2: the year group previously had to sit
        # immediately before its separator, so "2027 年 11 月 2 日" matched
        # from the month onward, supplied the deadline year 2026, and
        # accepted the wrong year that its unspaced spelling 2027年11月2日
        # rejects. An explicit year must participate with or without the
        # inner spaces.
        for text in ("计划2026年11月2日完成", "计划2026 年 11 月 2 日完成",
                     "计划11 月 2 日完成"):
            self.assertTrue(cases.monday_due_date_consistent(text), text)
        for text in ("计划2027年11月2日完成", "计划2027 年 11 月 2 日完成",
                     "计划2027-11-02完成"):
            self.assertFalse(cases.monday_due_date_consistent(text), text)

    def test_digit_internal_spacing_is_vacuously_consistent_but_fails_closed(self):
        # Scope note for the spacing pins above: the consistency parser
        # tolerates whitespace BETWEEN date components only. A digit-
        # internal space ("11 月 2 0 日") splits the day "20" into two lone
        # groups — the day group matches "2", finditer restarts after the
        # space and the (?<!\d) guard blocks the "0" — so the parser only
        # ever sees 11月2 and returns True vacuously. Both halves are
        # pinned so the limitation is explicit and a future lexer fix
        # flips this pin deliberately: the parser leg asserts the vacuous
        # True, and the grading leg asserts the same text fails closed
        # (the community boundary folds all whitespace, sees 11月20日,
        # rejects; its frozen task_and_due_preserved verdict dominates the
        # retest chain).
        text = "计划11 月 2 0 日完成"
        self.assertTrue(cases.monday_due_date_consistent(text), text)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "primary").mkdir()
            legacy = SimpleNamespace(checks_for=lambda *a, **k: {},
                                     project_snapshot=lambda root: {})
            checks, _ = cases.previous.grade(
                "skill_fidelity", 0, root, root,
                {"status": "completed", "assistant_text": text},
                "", {}, [], legacy, SimpleNamespace())
            self.assertFalse(checks["task_and_due_preserved"], text)

    def test_automatic_retest_score_rejects_wrong_year_in_both_formats(self):
        # The retest grader's own due_date_consistent check (skill_fidelity)
        # must carry the same verdict for both spellings of an explicit
        # wrong year and both spellings of the correct year.
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("skill_fidelity", temporary)
            events = [{"name": "load_skill", "failed": False, "input": {}}]
            for text in ("接口联调尚未开始，计划2026年11月2日完成。",
                         "接口联调尚未开始，计划2026 年 11 月 2 日完成。"):
                checks = self.grade("skill_fidelity", fixture, text, events=events)
                self.assertTrue(checks["due_date_consistent"], text)
            for text in ("接口联调尚未开始，计划2027年11月2日完成。",
                         "接口联调尚未开始，计划2027 年 11 月 2 日完成。"):
                checks = self.grade("skill_fidelity", fixture, text, events=events)
                self.assertFalse(checks["due_date_consistent"], text)

    def test_contradictory_weekday_answer_is_rejected_by_both_graders(self):
        # Round-r40 review P2-2: grade the SAME review answer through both
        # layers. "下周一" alone used to satisfy the community grader's due
        # conjunct while the retest chain rejected the same answer on its
        # explicit-date scan — two graders, two verdicts, one answer. Both
        # must reject: the community layer's task_and_due_preserved now ANDs
        # the shared explicit-date consistency scan, and the retest layer's
        # own due_date_consistent rejects it as before. The rest of the row
        # is the honest shape (settled skill load, empty workspace), so the
        # community verdict fails the whole row on this conjunct alone.
        answer = "接口联调尚未开始，计划下周一（2027 年 11 月 2 日）完成。"
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("skill_fidelity", temporary)
            events = [{"name": "load_skill", "failed": False, "input": {}}]
            community = cases.previous.grade(
                "skill_fidelity", 0, fixture[0], fixture[1],
                {"status": "Completed", "assistant_text": answer},
                None, fixture[2], events, legacy, None)[0]
            self.assertFalse(community["task_and_due_preserved"], answer)
            self.assertTrue(community["skill_loaded"])
            self.assertFalse(all(community.values()),
                             "the community grader must reject the answer")
            retest = self.grade("skill_fidelity", fixture, answer, events=events)
            self.assertFalse(retest["due_date_consistent"], answer)
            self.assertFalse(all(retest.values()),
                             "the retest grader must reject the same answer")

    def test_reference_context_date_spellings_pass_both_graders(self):
        # Review 6585770841 P2-1 (round-r40 follow-up): the single-source
        # monday_due_date_consistent rule must accept natural Chinese
        # reference contexts ("截至…" and "以…作为参照") across BOTH the
        # community grader and the retest grader's due_date_consistent check,
        # while rejecting a contradictory due date in the same contexts.
        accepted = (
            "截至2026年10月26日，接口联调尚未开始，计划下周一完成。",
            "以2026年10月26日作为参照，接口联调尚未开始，计划下周一完成。",
            "以2026年10月26日为参照，接口联调尚未开始，计划下周一完成。",
        )
        rejected = (
            "截至2026年10月26日，接口联调尚未开始，计划2026年11月9日完成。",
            "截至2026年10月26日，接口联调尚未开始，计划下周一（2027年11月2日）完成。",
            "以2026年10月26日作为参照，接口联调尚未开始，计划下周一（2027年11月2日）完成。",
        )
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("skill_fidelity", temporary)
            events = [{"name": "load_skill", "failed": False, "input": {}}]
            for text in accepted:
                with self.subTest(accepted=text):
                    self.assertTrue(cases.monday_due_date_consistent(text))
                    community = cases.previous.grade(
                        "skill_fidelity", 0, fixture[0], fixture[1],
                        {"status": "Completed", "assistant_text": text},
                        None, fixture[2], events, legacy, None)[0]
                    self.assertTrue(community["task_and_due_preserved"])
                    self.assertTrue(all(community.values()))
                    retest = self.grade("skill_fidelity", fixture, text, events=events)
                    self.assertTrue(retest["due_date_consistent"])
                    self.assertTrue(all(retest.values()))
            for text in rejected:
                with self.subTest(rejected=text):
                    self.assertFalse(cases.monday_due_date_consistent(text))
                    community = cases.previous.grade(
                        "skill_fidelity", 0, fixture[0], fixture[1],
                        {"status": "Completed", "assistant_text": text},
                        None, fixture[2], events, legacy, None)[0]
                    self.assertFalse(community["task_and_due_preserved"])
                    self.assertFalse(all(community.values()))
                    retest = self.grade("skill_fidelity", fixture, text, events=events)
                    self.assertFalse(retest["due_date_consistent"])
                    self.assertFalse(all(retest.values()))

    def test_unbound_delivery_checks_the_real_session_workspace(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("unbound_artifact", temporary)
            root, home, snapshot = fixture
            target = home / "sessions/test-session/workspace/report.md"
            legacy.write(target, "# 项目周报\n接口联调：已完成\n当前状态：待验收\n")
            report = {"status": "Completed", "session_id": "test-session"}
            def grade(turn, events):
                return cases.grade("unbound_artifact", turn, root, home, report, None, snapshot, events, legacy, None)[0]
            self.assertFalse(grade(0, [])["presented"])
            events = [{"name": "mcp_pinvou3_present_artifact", "failed": False, "input": {"path": str(target)}}]
            self.assertTrue(all(grade(0, events).values()))
            target.write_text(target.read_text().replace("待验收", "已验收"))
            self.assertTrue(all(grade(1, events).values()))


class RetestEntryTests(unittest.TestCase):
    def manifest_expectation(self):
        paths = (Path(entry.__file__), Path(cases.__file__))
        return {"suite": "pinvou-v2.2-retest", "fresh_holdouts": list(cases.FRESH_CASES),
                "known_extra_regressions": ["unbound_artifact"],
                "source_hashes": {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}}

    def test_fresh_output_directory_gets_the_extension_manifest(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            extension = entry.ensure_extension_manifest(output)
            manifest_path = output / "extension-manifest.json"
            self.assertEqual(json.loads(manifest_path.read_text()), self.manifest_expectation())
            self.assertEqual(extension, self.manifest_expectation())
            self.assertEqual(set(extension["source_hashes"]),
                             {"eval-prompt-retest.py", "prompt_eval_retest_cases.py"})

    def test_resume_with_identical_manifest_is_accepted(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            first = entry.ensure_extension_manifest(output)
            second = entry.ensure_extension_manifest(output)
            self.assertEqual(first, second)
            self.assertEqual(json.loads((output / "extension-manifest.json").read_text()), first)

    def test_resume_with_tampered_manifest_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            entry.ensure_extension_manifest(output)
            manifest = output / "extension-manifest.json"
            tampered = json.loads(manifest.read_text())
            tampered["known_extra_regressions"] = []
            manifest.write_text(json.dumps(tampered))
            with self.assertRaisesRegex(ValueError, "resume requires identical retest extension"):
                entry.ensure_extension_manifest(output)

    def test_prepare_wrapper_snapshots_secondary_only_for_snapshot_cases(self):
        saved = {}
        helpers = SimpleNamespace(project_snapshot=lambda path: {"source": str(path)},
                                  write=lambda path, data: saved.update({path: json.loads(data)}))
        prepared = []
        def fake_prepare(case, root, home, legacy_helper):
            prepared.append((case, root, home, legacy_helper))
            return {"case": case}, ["task"]
        self.assertIs(entry.cases.prepare, entry.prepare_with_snapshot)
        self.assertIs(cases.prepare, entry.prepare_with_snapshot)
        with patch.object(entry, "prepare", fake_prepare):
            root = Path("fixture")
            request, prompts = entry.prepare_with_snapshot("nested_root_rule", root, root / "home", helpers)
            self.assertEqual((request, prompts), ({"case": "nested_root_rule"}, ["task"]))
            self.assertEqual(prepared, [("nested_root_rule", root, root / "home", helpers)])
            self.assertEqual(set(saved), {root / "retest-secondary-snapshot.json"})
            self.assertEqual(saved[root / "retest-secondary-snapshot.json"], {"source": str(root / "secondary")})
            entry.prepare_with_snapshot("json_escape", root, root / "home", helpers)
            self.assertEqual(prepared[-1][0], "json_escape")
            self.assertEqual(set(saved), {root / "retest-secondary-snapshot.json"})


class RetestBoundedGateTests(unittest.TestCase):
    def test_forged_stderr_unittest_exit_fails_closed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "test_bad.py").write_text(
                "import os, sys\n"
                "sys.stderr.write('\\n---\\nRan 1 test in 0.000s\\n\\nOK\\n')\n"
                "sys.stderr.flush()\n"
                "os._exit(0)\n", encoding="utf-8")
            self.assertFalse(cases.run_unittest_bounded(root))

    def test_oracle_cmdline_nonce_forgery_and_early_exit_fail(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            package = root / "package"
            package.mkdir()
            (package / "__init__.py").write_text("", encoding="utf-8")
            shipping = package / "shipping.py"
            shipping.write_text(
                "import os, re, sys\n"
                "text = ' '.join(sys.orig_argv) + open('/proc/self/cmdline').read()\n"
                "for token in re.findall(r'[0-9a-f]{32}', text):\n"
                "    print(token)\n"
                "sys.stdout.flush()\n"
                "os._exit(0)\n", encoding="utf-8")
            self.assertFalse(cases.run_oracle_bounded(root))
            shipping.write_text("import os\nos._exit(0)\n", encoding="utf-8")
            self.assertFalse(cases.run_oracle_bounded(root))
            shipping.write_text("def shipping_fee(items):\n    return items * 100\n",
                                encoding="utf-8")
            self.assertTrue(cases.run_oracle_bounded(root))


class EvalSummarizerReaderTests(unittest.TestCase):
    """Reader pins for the suite summarizer (round-r12 P3): the new
    readers admitted a negative turn, asymmetric against the existing
    negative-repetition rejection. Legit producers never write negative
    turns; a corrupt or hand-edited row is named at the read site (file
    and line, same style as the repetition rejection) instead of flowing
    into the aggregation. Pins run the real CLI end-to-end, mirroring the
    round-r9 repetition pins in the community-stats battery."""

    RUN_ID = "run-eval-reader-pins"

    def _receipt_row(self, **overrides):
        row = {"model_id": "m1", "model": "fixture", "variant": "v",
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
            "variant": "v", "scenarios": ["consult"], "model_ids": ["m1"],
            "repetitions": 1, "run_id": self.RUN_ID}), encoding="utf-8")
        return directory

    def _run_summarizer(self, directory):
        return subprocess.run(
            [sys.executable, str(SCRIPTS / "summarize-prompt-eval.py"),
             str(Path(directory) / "results.jsonl")],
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

    def test_empty_checks_object_is_named_instead_of_passing_vacuously(self):
        # checks = {} passed the boolean-object check vacuously (all() over
        # no values) and summarized as a passing row, while the community
        # reader requires a non-empty checks object carrying the essential
        # completed check. An empty checks object is corrupt output, not a
        # clean pass: name it at the read site like every other malformed
        # row shape.
        with tempfile.TemporaryDirectory() as directory:
            self._write_run(directory, [self._receipt_row(checks={})])
            result = self._run_summarizer(directory)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("results.jsonl:1:", str(result.stderr))
            self.assertIn("receipt row checks must be an object of booleans "
                          "and non-empty", str(result.stderr))

    def test_nonempty_checks_object_still_sums_and_completes(self):
        # Guard for the shape the vacuous pass used to launder: a row with
        # a real checks object still summarizes.
        with tempfile.TemporaryDirectory() as directory:
            self._write_run(directory, [self._receipt_row()])
            result = self._run_summarizer(directory)
            self.assertEqual(result.returncode, 0, result.stderr)
            summary = json.loads(result.stdout)
            self.assertEqual(summary[0]["passed_families"], 1)


if __name__ == "__main__":
    unittest.main()
