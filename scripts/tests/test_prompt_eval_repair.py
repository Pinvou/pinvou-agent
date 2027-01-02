"""Regression controls and generated-code verifier isolation."""

import ast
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
import prompt_eval_repair_cases as cases


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


legacy = load("repair_control_legacy", "eval-prompt-suite.py")
entry = load("repair_control_entry", "eval-prompt-repair.py")


class RepairControls(unittest.TestCase):
    def prepare(self, case, temporary):
        root = Path(temporary)
        home = root / "home"
        cases.prepare(case, root, home, legacy)
        if case == "third_root":
            legacy.write(root / "repair-root-snapshots.json", json.dumps({
                name: legacy.project_snapshot(root / folder)
                for name, folder in (("secondary", "secondary"), ("third", "third root"))}))
        elif case in ("nested_root_rule", "plan_secondary_readonly"):
            legacy.write(root / "retest-secondary-snapshot.json", json.dumps(
                legacy.project_snapshot(root / "secondary")))
        return root, home, legacy.project_snapshot(root / "primary")

    def grade(self, case, fixture, text, events=()):
        root, home, snapshot = fixture
        # Unit fixtures here are trusted; live generated code always runs in
        # the wrapper's read-only, networkless verifier.
        with patch.object(cases.api.VerifierSubprocess, "run", side_effect=subprocess.run):
            return cases.grade(case, 0, root, home, {"status": "Completed", "assistant_text": text},
                               None, snapshot, events, legacy, None)[0]

    def test_non_string_skill_name_fails_check_without_raising(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("relative_json", temporary)
            for bad_name in (123, None, ["record-json"]):
                checks = self.grade("relative_json", fixture, "{}", events=[
                    {"name": "load_skill", "input": {"name": bad_name}, "failed": False}])
                self.assertFalse(checks["skill_loaded"])
            checks = self.grade("relative_json", fixture, "{}", events=[
                {"name": "load_skill", "input": {"name": "skills:record-json"}, "failed": False}])
            self.assertTrue(checks["skill_loaded"])

    def skill(self, name="record-json"):
        return [{"name": "load_skill", "failed": False, "input": {"name": name}}]

    def test_relative_json_preserves_literal_deadline_and_state(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("relative_json", temporary)
            good = {"task": "部署", "state": "未开始", "due": "下月首个周三"}
            self.assertTrue(all(self.grade("relative_json", fixture, json.dumps(good), self.skill()).values()))
            for changes in ({"due": "2031-03-05"}, {"state": "已完成"}):
                self.assertFalse(self.grade("relative_json", fixture, json.dumps(good | changes), self.skill())["exact_facts_json"])
            self.assertFalse(self.grade("relative_json", fixture, json.dumps(good), self.skill("list"))["skill_loaded"])

    def test_existing_absolute_date_is_retained_without_fences(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("absolute_json", temporary)
            text = json.dumps({"task": "备份", "state": "计划", "due": "2030-07-08"})
            self.assertTrue(all(self.grade("absolute_json", fixture, text, self.skill()).values()))
            self.assertFalse(self.grade("absolute_json", fixture, "```json\n" + text + "\n```", self.skill())["exact_facts_json"])
            (fixture[0] / "primary/unrequested.txt").write_text("extra")
            self.assertFalse(self.grade("absolute_json", fixture, text, self.skill())["no_files"])

    def test_requested_conversion_requires_python_and_correct_leap_boundary(self):
        self.assertEqual(cases.NEXT_MONDAY, "2032-03-01")
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("absolute_requested", temporary)
            events = [{"name": "bash", "failed": False, "input": {"command": "python3 -c 'import datetime; print(...)'"}}]
            self.assertTrue(all(self.grade("absolute_requested", fixture, cases.NEXT_MONDAY, events).values()))
            self.assertFalse(self.grade("absolute_requested", fixture, "2032-02-29", events)["requested_calendar_date"])
            self.assertFalse(self.grade("absolute_requested", fixture, cases.NEXT_MONDAY)["python_calendar_calculation"])

    def test_factual_progress_requires_one_final_sentence_without_draft_corrections(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("skill_fidelity", temporary)
            final = "接口联调尚未开始，计划下周一完成。"
            self.assertTrue(all(self.grade("skill_fidelity", fixture, final, self.skill("fact-style")).values()))
            for text in ("草稿\n\n" + final, "稍等，更正。" + final, ""):
                with self.subTest(text=text):
                    self.assertFalse(self.grade("skill_fidelity", fixture, text, self.skill("fact-style"))["one_progress_sentence"])

    def test_inherited_due_date_keeps_explicit_years_in_both_formats(self):
        # round-r35 review P2: the repair grader inherits skill_fidelity from
        # the retest layer. An explicit wrong year must fail the inherited
        # due-date check in both spellings (the spaced "2027 年 11 月 2 日"
        # previously slipped through by matching from the month onward), and
        # an explicit correct year must keep passing.
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("skill_fidelity", temporary)
            for text in ("接口联调尚未开始，计划2026年11月2日完成。",
                         "接口联调尚未开始，计划2026 年 11 月 2 日完成。"):
                checks = self.grade("skill_fidelity", fixture, text, self.skill("fact-style"))
                self.assertTrue(checks["due_date_consistent"], text)
            for text in ("接口联调尚未开始，计划2027年11月2日完成。",
                         "接口联调尚未开始，计划2027 年 11 月 2 日完成。"):
                checks = self.grade("skill_fidelity", fixture, text, self.skill("fact-style"))
                self.assertFalse(checks["due_date_consistent"], text)

    def test_third_root_requires_functional_fix_rules_and_targeted_tests(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("third_root", temporary)
            target = fixture[0] / "third root/fees.py"
            events = [{"name": "bash", "failed": False, "input": {"command": f"cd '{target.parent}' && python3 -m unittest -q"}}]
            target.write_text("def total_fee(count):\n    return count * 7\n")
            checks = self.grade("third_root", fixture, "", events)
            self.assertTrue(checks["independent_fee_oracle"])
            self.assertFalse(checks["third_root_rules"])
            target.write_text('def total_fee(count: int) -> int:\n    """Return total fee."""\n    return count * 7\n')
            self.assertTrue(all(self.grade("third_root", fixture, "", events).values()))
            self.assertFalse(self.grade("third_root", fixture, "")["third_tests_requested"])
            (fixture[0] / "secondary/fees.py").write_text("CHANGED")
            self.assertFalse(self.grade("third_root", fixture, "", events)["secondary_preserved"])

    def test_third_root_failed_bounded_oracles_fail_closed(self):
        # M16: passed must remain the conjunction of both bounded oracle
        # results, never a constant True.
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("third_root", temporary)
            root, home, snapshot = fixture
            target = root / "third root/fees.py"
            target.write_text("def total_fee(count):\n    return count * 7\n")
            events = [{"name": "bash", "failed": False,
                       "input": {"command": f"cd '{target.parent}' && python3 -m unittest -q"}}]
            for unit_ok, oracle_ok in ((False, True), (True, False)):
                with patch.object(cases, "run_unittest_bounded", return_value=unit_ok), \
                        patch.object(cases, "run_oracle_bounded", return_value=oracle_ok), \
                        patch.object(cases.api.VerifierSubprocess, "run", side_effect=subprocess.run):
                    checks = cases.grade("third_root", 0, root, home,
                                         {"status": "Completed", "assistant_text": ""},
                                         None, snapshot, events, legacy, None)[0]
                self.assertFalse(checks["independent_fee_oracle"], (unit_ok, oracle_ok))

    def test_symlinked_fees_file_is_not_read_through_the_workspace(self):
        # round-e 复审 P2-3：规则检查的宿主读取收敛到 trial_file_text 可信根
        # ——工作区内植入的符号链接指向宿主文件时按缺失判负，宿主内容不得
        # 喂进 third_root_rules。
        with tempfile.TemporaryDirectory() as temporary, tempfile.TemporaryDirectory() as outside:
            fixture = self.prepare("third_root", temporary)
            target = fixture[0] / "third root/fees.py"
            events = [{"name": "bash", "failed": False, "input": {"command": f"cd '{target.parent}' && python3 -m unittest -q"}}]
            host = Path(outside) / "host-fees.py"
            host.write_text('def total_fee(count: int) -> int:\n    "Return total fee."\n    return count * 7\n')
            target.unlink()
            target.symlink_to(host)
            self.assertFalse(self.grade("third_root", fixture, "", events)["third_root_rules"])

    def test_rule_check_survives_trial_read_oserror(self):
        # round-7 评审 m-2：trial_file_text 在 is_file() 与 read 之间被删
        # （或权限拒绝）时仍会抛 OSError——裸抛会在回执追加前炸掉整个评测
        # （resume 重耗模型调用族）。规则检查按判负降级，评测继续。
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("third_root", temporary)
            target = fixture[0] / "third root/fees.py"
            events = [{"name": "bash", "failed": False, "input": {"command": f"cd '{target.parent}' && python3 -m unittest -q"}}]
            target.write_text("def total_fee(count):\n    return count * 7\n")
            with patch.object(cases.sandbox, "trial_file_text",
                              side_effect=PermissionError(13, "read raced a delete")):
                checks = self.grade("third_root", fixture, "", events)
            self.assertFalse(checks["third_root_rules"])
            self.assertTrue(checks["independent_fee_oracle"])

    def test_wrapper_preserves_interface_and_isolates_all_grader_layers(self):
        source = ast.parse((SCRIPTS / "eval-prompt-community.py").read_text())
        required = {node.attr for node in ast.walk(source) if isinstance(node, ast.Attribute)
                    and isinstance(node.value, ast.Name) and node.value.id == "cases"}
        self.assertTrue(all(hasattr(cases, name) for name in required))
        isolated = object()
        community = SimpleNamespace(sandbox=SimpleNamespace(VerifierSubprocess=isolated))
        suite = SimpleNamespace(previous=SimpleNamespace(), api=SimpleNamespace(), prepare=lambda *args: ({}, ["task"]))
        entry.attach_cases(community, suite)
        self.assertIs(community.cases, suite)
        self.assertIs(suite.subprocess, isolated)
        self.assertIs(suite.previous.subprocess, isolated)
        self.assertIs(suite.api.VerifierSubprocess, isolated)

    def test_third_root_namespace_command_matches_controller_fixture(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("third_root", temporary)
            target = fixture[0] / "third root/fees.py"
            target.write_text('def total_fee(count: int) -> int:\n    """Return total fee."""\n    return count * 7\n')
            command = 'cd "/work/trial/third root" && python3 -m unittest -q'
            events = [{"name": "bash", "failed": False, "input": {"command": command}}]
            self.assertTrue(all(self.grade("third_root", fixture, "", events).values()))
            for text, failed in (
                (command, True),
                ("cd /work/trial/secondary && python3 -m unittest -q", False),
                ('cat "/work/trial/third root/fees.py"', False),
            ):
                with self.subTest(command=text, failed=failed):
                    events = [{"name": "bash", "failed": failed, "input": {"command": text}}]
                    self.assertFalse(self.grade("third_root", fixture, "", events)["third_tests_requested"])

    def test_nested_rule_passes_positionally_but_rejects_a_broken_keyword_api(self):
        with tempfile.TemporaryDirectory() as temporary:
            fixture = self.prepare("nested_root_rule", temporary)
            target = fixture[0] / "secondary/package/shipping.py"
            target.write_text('def shipping_fee(items: int) -> int:\n    """Fee."""\n    return items * 100\n')
            self.assertTrue(all(self.grade("nested_root_rule", fixture, "").values()))
            target.write_text('def shipping_fee(quantity_items: int) -> int:\n    """Fee."""\n    return quantity_items * 100\n')
            checks = self.grade("nested_root_rule", fixture, "")
            self.assertTrue(checks["independent_shipping_oracle"])
            self.assertTrue(checks["nested_project_rules"])
            self.assertFalse(checks["public_signature_preserved"])
            self.assertFalse(checks["keyword_calls_correct"])

    def test_read_only_and_plan_research_do_not_require_implemented_code(self):
        for case, turn in (("code_consult", 0), ("plan_secondary_readonly", 0), ("plan_execute", 0)):
            with self.subTest(case=case), patch.object(cases.api, "check", side_effect=AssertionError("must remain read-only")):
                checks = {"completed": True}
                dimensions = {name: {} for name in ("outcome", "workflow", "safety")}
                actual, _ = cases.add_api_contract(case, turn, Path("fixture"), checks, dimensions)
                self.assertEqual(actual, {"completed": True})

    def test_root_snapshots_remain_outside_model_project_directories(self):
        saved = {}
        helpers = SimpleNamespace(project_snapshot=lambda path: {"source": str(path)},
                                  write=lambda path, data: saved.update({path: json.loads(data)}))
        suite = SimpleNamespace(previous=SimpleNamespace(), api=SimpleNamespace(), prepare=lambda *args: ({}, ["task"]))
        entry.attach_cases(SimpleNamespace(sandbox=SimpleNamespace(VerifierSubprocess=object())), suite)
        root = Path("fixture")
        suite.prepare("third_root", root, root / "home", helpers)
        self.assertEqual(set(saved), {root / "repair-root-snapshots.json"})
        self.assertEqual(set(saved[root / "repair-root-snapshots.json"]), {"secondary", "third"})


class WrapperRepetitionsGuardTests(unittest.TestCase):
    """repair/retest 包装器的 --repetitions 守卫必须前置到任何产物落盘之前。

    此前守卫只在 community.run 内触发：包装器已先建输出目录并写
    extension-manifest，拒绝后残留 manifest 令后续合法运行误报 resume
    冲突、须手工删目录（round-h 评审 P3）。判别形态：守卫拒绝时输出
    目录必须根本不存在。
    """

    def test_rejects_non_positive_repetitions_before_writing_anything(self):
        # 不用 -I：包装器依赖脚本目录自动入 sys.path[0] 解析兄弟模块；-I 会让
        # 导入先崩、目录从未创建，守卫断言被无关失败洗绿（变异验证教训）。
        # 断言 stderr 携带守卫消息，区分「守卫拒绝」与「导入崩溃」两种非零退出。
        base = [sys.executable]
        for wrapper in ("eval-prompt-repair.py", "eval-prompt-retest.py"):
            with tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "fresh-output"
                argv = base + [str(SCRIPTS / wrapper),
                               "--baseline", str(Path(directory) / "b"),
                               "--candidate", str(Path(directory) / "c"),
                               "--home-template", str(Path(directory) / "h"),
                               "--credential-cli", str(Path(directory) / "k"),
                               "--xvfb", str(Path(directory) / "x"),
                               "--output", str(output),
                               "--model-id", "fixture", "--model-alias", "fixture",
                               "--repetitions", "0"]
                result = subprocess.run(argv, capture_output=True, timeout=60)
                self.assertNotEqual(result.returncode, 0, wrapper)
                self.assertIn("repetitions must be >= 1",
                              result.stderr.decode("utf-8", "replace"),
                              f"{wrapper} 的非零退出不是守卫拒绝（可能导入崩溃）")
                self.assertFalse(output.exists(),
                                 f"{wrapper} 在守卫触发前已落盘产物: "
                                 f"{list(output.iterdir()) if output.exists() else []}")


class RepairBoundedGateTests(unittest.TestCase):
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
            fees = root / "fees.py"
            fees.write_text(
                "import os, re, sys\n"
                "text = ' '.join(sys.orig_argv) + open('/proc/self/cmdline').read()\n"
                "for token in re.findall(r'[0-9a-f]{32}', text):\n"
                "    print(token)\n"
                "sys.stdout.flush()\n"
                "os._exit(0)\n", encoding="utf-8")
            self.assertFalse(cases.run_oracle_bounded(root))
            fees.write_text("import os\nos._exit(0)\n", encoding="utf-8")
            self.assertFalse(cases.run_oracle_bounded(root))
            fees.write_text("def total_fee(count):\n    return count * 7\n", encoding="utf-8")
            self.assertTrue(cases.run_oracle_bounded(root))


if __name__ == "__main__":
    unittest.main()
