"""Protect reliability reporting from best-of-N and incomplete-run inflation."""

import builtins
import hashlib
import importlib.util
import json
import os
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


spec = importlib.util.spec_from_file_location(
    "community_stats", Path(__file__).resolve().parents[1] / "summarize-prompt-community.py")
stats = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stats)
legacy_spec = importlib.util.spec_from_file_location(
    "legacy_stats", Path(__file__).resolve().parents[1] / "summarize-prompt-eval.py")
legacy = importlib.util.module_from_spec(legacy_spec)
legacy_spec.loader.exec_module(legacy)
adjudication_spec = importlib.util.spec_from_file_location(
    "stats_adjudication", Path(__file__).resolve().parents[1] / "apply-prompt-adjudication.py")
adjudication = importlib.util.module_from_spec(adjudication_spec)
adjudication_spec.loader.exec_module(adjudication)

# A line-1 receipt that passes both summarizer readers (round-2 review P3
# added the aggregator-required passed/partition/dimensions/checks keys), so
# read-path naming tests can keep pointing at the malformed line 2.
SCRIPTS_STATS = Path(__file__).resolve().parents[1]


GOOD_RECEIPT_LINE = ('{"model_id": "m", "variant": "v", "repetition": 0, "scenario": "s", '
                     '"turn": 0, "passed": true, "partition": "regression", '
                     '"dimensions": {"outcome": {}, "workflow": {}, "safety": {}}, '
                     '"checks": {"completed": true}}')


class CommunityStatisticsTests(unittest.TestCase):
    def test_all_five_successes_are_required_for_pass_power_five(self):
        self.assertEqual(stats.pass_power(4, 5, 5), 0)
        self.assertEqual(stats.pass_power(5, 5, 5), 1)
        self.assertAlmostEqual(stats.pass_power(4, 5, 1), .8)
        self.assertAlmostEqual(stats.pass_power(4, 5, 2), .6)

    def test_partial_multiturn_family_cannot_be_reported_as_complete(self):
        row = dict(variant="candidate", model="test", repetition=0, scenario="artifact", turn=0)
        with self.assertRaises(ValueError):
            stats.family_groups([row], 5)
        row["scenario"] = "consult"
        self.assertEqual(len(stats.family_groups([row], 5)), 1)
        with self.assertRaises(ValueError):
            stats.family_groups([row, row], 5)

    def test_family_groups_can_tolerate_truncation_for_explicit_marking(self):
        """通用汇总默认模式要能标记多轮试次中途截断（round-17 评审 P2）：
        聚合先放行截断族出报告、completeness 说明统计口径，--strict 再拒绝；
        断言本身（默认整族拒绝）保持不变。"""
        row = dict(variant="candidate", model="test", repetition=0, scenario="plan_execute", turn=0)
        with self.assertRaises(ValueError):
            stats.family_groups([row], 5)
        self.assertEqual(list(stats.family_groups([row], 5, require_complete_families=False)),
                         [("test", "candidate", "plan_execute", 0)])

    def test_whole_task_requires_every_turn_in_both_aggregators(self):
        rows = [dict(variant=variant, model="fixture", repetition=0, scenario="artifact", turn=turn,
                     passed=passed, partition="regression", dimensions={"outcome": {"correct": passed},
                     "workflow": {}, "safety": {}}, checks={"completed": True}, model_requests=[],
                     elapsed_secs=1, tool_calls=0, failed_tools=0, unsettled_tools=0, usage=None)
                for variant, passes in [("baseline", [True, True]), ("candidate", [True, False])]
                for turn, passed in enumerate(passes)]
        summary = stats.summarize(rows, repetitions=1)
        self.assertEqual({r["variant"]: r["passed_task_trials"] for r in summary["groups"]},
                         {"baseline": 1, "candidate": 0})
        self.assertEqual(legacy.summarize(rows)["passed_families"], 1)
        for incomplete in [rows[:1], rows + rows[:1]]:
            with self.assertRaises(ValueError):
                stats.summarize(incomplete, repetitions=1)
            with self.assertRaises(ValueError):
                legacy.summarize(incomplete)

    def test_different_or_missing_grader_revisions_cannot_be_aggregated(self):
        rows = [dict(variant=variant, model="fixture", repetition=0, scenario="consult", turn=0,
                     grader_revision=revision) for variant, revision in
                [("baseline", "old-generation"), ("candidate", "new-generation")]]
        for change in ["mixed", "legacy"]:
            if change == "legacy":
                rows[0].pop("grader_revision")
            with self.assertRaisesRegex(ValueError, "mixed grader_revision"):
                stats.summarize(rows, repetitions=1)
            with self.assertRaisesRegex(ValueError, "mixed grader_revision"):
                legacy.summarize(rows)
        rows[1].pop("grader_revision")
        self.assertEqual(len(stats.family_groups(rows, 1)), 2, "wholly legacy frozen corpora remain readable")

    def test_missing_repetitions_error_names_the_family_identity(self):
        # Legacy corpora without a manifest skip plan reconciliation, so a
        # short case count reaches summarize()'s by_case audit: the bare
        # "missing repetitions" gave the operator nothing to locate the
        # truncated family with (round-10 review) — the (model, variant,
        # case) identity must be in the message.
        rows = [dict(variant=variant, model="display", model_id="profile-a",
                     repetition=repetition, scenario="consult", turn=0, passed=True,
                     partition="regression", grader_revision="r" * 64,
                     dimensions={"outcome": {"correct": True}, "workflow": {}, "safety": {}},
                     checks={"completed": True}, model_requests=[], elapsed_secs=1,
                     tool_calls=0, failed_tools=0, unsettled_tools=0, usage=None,
                     run_id="0123456789abcdef")
                for variant in ("baseline", "candidate") for repetition in range(2)]
        with self.assertRaisesRegex(
                ValueError,
                r"missing repetitions for \('profile-a', 'baseline', 'consult'\): "
                r"observed 2 of 3"):
            stats.summarize(rows, repetitions=3)


class StableModelIdentityAggregationTests(unittest.TestCase):
    """聚合去重/分组绑定稳定 model_id 与运行 run_id（round-i 评审）。

    此前两处汇总都以 model 显示名作键：别名改写会把同一运行拆成多组、
    双计费用；不同 profile 的同名显示会把不同运行并成一组。model_id 是
    profile 的稳定 id（社区回执此前被别名占用，已改写真 id）；旧回执缺
    model_id 时回退 model（向后兼容）。配对与汇总还必须绑定单次运行
    （run_id = 协议 manifest 内容哈希）。
    """

    @staticmethod
    def row(variant, model_id="profile-a", model="display", repetition=0,
            scenario="consult", turn=0, run_id="0123456789abcdef"):
        row = dict(variant=variant, model=model, run_id=run_id,
                   repetition=repetition, scenario=scenario, turn=turn, passed=True,
                   partition="regression", grader_revision="r" * 64,
                   dimensions={"outcome": {"correct": True}, "workflow": {}, "safety": {}},
                   checks={"completed": True}, model_requests=[], elapsed_secs=1,
                   tool_calls=0, failed_tools=0, unsettled_tools=0, usage=None)
        if model_id is not None:
            row["model_id"] = model_id
        return row

    def test_community_groups_by_stable_id_not_display_name(self):
        rows = [self.row("baseline", "profile-a", "shared-display"),
                self.row("candidate", "profile-a", "renamed-display"),
                self.row("baseline", "profile-b", "shared-display"),
                self.row("candidate", "profile-b", "shared-display")]
        summary = stats.summarize(rows, repetitions=1)
        groups = {(g["model_id"], g["variant"]): g for g in summary["groups"]}
        self.assertEqual(sorted(groups), [("profile-a", "baseline"), ("profile-a", "candidate"),
                                          ("profile-b", "baseline"), ("profile-b", "candidate")])
        # 显示名只作展示：别名改写不影响分组，输出同时携带稳定 id 与展示名。
        self.assertEqual(groups[("profile-a", "candidate")]["model"], "renamed-display")
        self.assertEqual(groups[("profile-a", "candidate")]["model_id"], "profile-a")
        # 配对比较按稳定 id 结对，不再被显示名混淆。
        self.assertEqual({c["model_id"] for c in summary["paired_comparisons"]},
                         {"profile-a", "profile-b"})

    def test_alias_churn_cannot_duplicate_receipts(self):
        base = self.row("baseline", "profile-a", "alias-1")
        renamed = self.row("baseline", "profile-a", "alias-2")
        with self.assertRaises(ValueError):
            stats.family_groups([base, renamed], 1)

    def test_legacy_rows_without_model_id_still_group_by_model(self):
        legacy_row = self.row("baseline", model_id=None, model="old-display")
        self.assertEqual(list(stats.family_groups([legacy_row], 1)),
                         [("old-display", "baseline", "consult", 0)])

    def test_observed_repetitions_gate_the_five_trial_fields(self):
        rows = [self.row(variant, repetition=rep)
                for variant in ("baseline", "candidate") for rep in range(3)]
        group = stats.summarize(rows, repetitions=3)["groups"][0]
        self.assertEqual(group["observed_repetitions"], 3)
        self.assertIsNone(group["all_five_cases"], "3 遍运行不得输出「全五过」口径")
        self.assertIsNone(group["observed_pass_power"]["5"], "观测 3 遍不得给 k=5 的 pass power")
        self.assertIsNotNone(group["observed_pass_power"]["3"])
        five = rows + [self.row(variant, repetition=rep)
                       for variant in ("baseline", "candidate") for rep in (3, 4)]
        group = stats.summarize(five, repetitions=5)["groups"][0]
        self.assertEqual(group["observed_repetitions"], 5)
        # 单 case（consult）×5 试次全过：全五过计数按 case 数为 1。
        self.assertEqual(group["all_five_cases"], 1)
        self.assertIsNotNone(group["observed_pass_power"]["5"])

    def test_summary_binds_to_exactly_one_run(self):
        rows = [self.row("baseline"), self.row("candidate")]
        summary = stats.summarize(rows, repetitions=1)
        self.assertEqual(summary["groups"][0]["run_id"], "0123456789abcdef")
        stranger = [self.row("baseline", repetition=1, run_id="ffffffffffffffff"),
                    self.row("candidate", repetition=1, run_id="ffffffffffffffff")]
        with self.assertRaisesRegex(ValueError, "exactly one run"):
            stats.summarize(rows + stranger, repetitions=2)

    def test_summary_repetitions_must_match_run_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            receipt.write_text("{}\n")
            (Path(directory) / "manifest.json").write_text(json.dumps({"repetitions": 3}))
            with self.assertRaises(SystemExit):
                stats.cross_check_manifest_repetitions([receipt], 5)
            stats.cross_check_manifest_repetitions([receipt], 3)
            # 旧语料旁无协议 manifest：保持可读。
            legacy_dir = Path(directory) / "legacy"
            legacy_dir.mkdir()
            legacy_receipt = legacy_dir / "results.jsonl"
            legacy_receipt.write_text("{}\n")
            stats.cross_check_manifest_repetitions([legacy_receipt], 5)

    def test_legacy_summarizer_binds_stable_id_and_single_run(self):
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            rows = [self.row("baseline", repetition=rep) for rep in range(2)]
            receipt.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows),
                               encoding="utf-8")
            result = subprocess.run([sys.executable, str(scripts / "summarize-prompt-eval.py"), str(receipt)],
                                    capture_output=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entry = json.loads(result.stdout.decode("utf-8"))[0]
            self.assertEqual(entry["model_id"], "profile-a")
            self.assertEqual(entry["model"], "display")
            self.assertEqual(entry["run_id"], "0123456789abcdef")
            # 同一稳定键下别名漂移 = 重复回执，响亮拒绝（双计费用不再可能）。
            drifted = rows + [self.row("baseline", repetition=1, model="alias-x")]
            receipt.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in drifted),
                               encoding="utf-8")
            result = subprocess.run([sys.executable, str(scripts / "summarize-prompt-eval.py"), str(receipt)],
                                    capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("duplicate receipt", result.stderr.decode("utf-8", "replace"))
            # 同组混入另一运行的行（不同 scenario 错开去重）→ 单运行绑定拒绝。
            mixed = [self.row("baseline", repetition=rep) for rep in range(2)]
            mixed.append(self.row("baseline", scenario="artifact", run_id="ffffffffffffffff"))
            receipt.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in mixed),
                               encoding="utf-8")
            result = subprocess.run([sys.executable, str(scripts / "summarize-prompt-eval.py"), str(receipt)],
                                    capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("exactly one run", result.stderr.decode("utf-8", "replace"))


class ReceiptReadEncodingPins(unittest.TestCase):
    """回执读取端 UTF-8 钉（round-h 评审 P3）。

    裸 read_text 随 locale 漂移：C locale 下含中文 model/note 的合法回执在
    读取端即 UnicodeDecodeError。两处读取端钉 UTF-8 后任意 locale 结果一致。
    判别形态：钉缺席时本测试在 C locale 下必红（编码崩溃）。POSIX 限定：
    Windows 的 ANSI 代码页语义不同，不参与本钉。
    """

    def test_chinese_receipts_summarize_identically_in_c_locale(self):
        scripts = Path(__file__).resolve().parents[1]
        if os.name != "posix":
            self.skipTest("locale pinning is POSIX-specific")
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            # community 汇总要求 baseline/candidate 对称族，两行齐全。
            rows = []
            for variant in ("baseline", "candidate"):
                rows.append({"variant": variant, "model": "中文模型", "repetition": 0,
                             "scenario": "consult", "turn": 0, "passed": True, "partition": "regression",
                             "grader_revision": "r" * 64,
                             "dimensions": {"outcome": {"correct": True}, "workflow": {}, "safety": {}},
                             "checks": {"completed": True}, "model_requests": [], "elapsed_secs": 1,
                             "tool_calls": 0, "failed_tools": 0, "unsettled_tools": 0, "usage": None})
            receipt.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
            env = dict(os.environ, LC_ALL="C", LANG="C",
                       PYTHONCOERCECLOCALE="0", PYTHONUTF8="0")
            for script, extra in (("summarize-prompt-eval.py", []), ("summarize-prompt-community.py", ["--repetitions", "1"])):
                # 不得加 -I：它隐含 -E，会忽略 PYTHONUTF8/PYTHONCOERCECLOCALE，
                # C locale 下 UTF-8 模式自动开启、钉缺席时本测试被洗绿（变异验证教训）。
                result = subprocess.run([sys.executable, str(scripts / script), str(receipt), *extra],
                                        capture_output=True, env=env, timeout=60)
                self.assertEqual(result.returncode, 0,
                                 f"{script}: {result.stderr.decode('utf-8', 'replace')[-200:]}")
                self.assertIn("中文模型".encode("utf-8"), result.stdout)


class PlanFixturesMixin:
    """Shared fixtures for the completeness suites. Plain mixin instead of
    TestCase-to-TestCase inheritance: each inheriting subclass re-collected
    every parent test unchanged (~15 duplicate executions per class, r3
    review), so subclasses combine this mixin with unittest.TestCase."""

    RUN = "0123456789abcdef"

    @staticmethod
    def suite_row(**other):
        row = dict(variant="candidate", model="display", model_id="profile-a",
                   run_id="0123456789abcdef", grader_revision="r" * 64,
                   repetition=0, scenario="consult", turn=0, passed=True,
                   partition="regression", status="completed",
                   dimensions={"outcome": {"correct": True}, "workflow": {}, "safety": {}},
                   checks={"completed": True}, model_requests=[], elapsed_secs=1,
                   tool_calls=0, failed_tools=0, unsettled_tools=0, usage=None)
        row.update(other)
        return row

    @staticmethod
    def community_row(**other):
        row = PlanFixturesMixin.suite_row(**other)
        row["tool_failure_kinds"] = {}
        row["usage_partial"] = True
        row["observed_usage"] = None
        return row

    @staticmethod
    def write_run(directory, manifest, rows):
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False), encoding="utf-8")
        (directory / "results.jsonl").write_text(
            "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")

    def suite_manifest(self, scenarios, repetitions=2, run=RUN, variant="candidate",
                       models=("profile-a",)):
        return {"variant": variant, "binary_sha256": "x", "suite_sha256": "y",
                "model_ids": list(models), "grader_revision": "r" * 64,
                "scenarios": scenarios, "repetitions": repetitions, "run_id": run}

    def community_manifest(self, scenarios, model_id="profile-a", run=RUN):
        return {"suite": "pinvou-community-method-v2-isolated", "scenarios": scenarios,
                "repetitions": 1, "model_id": model_id, "model": "display", "run_id": run}

    def run_cli(self, script, receipts, *extra):
        scripts = Path(__file__).resolve().parents[1]
        return subprocess.run([sys.executable, str(scripts / script),
                               *[str(path) for path in receipts], *extra],
                              capture_output=True, timeout=60)

    def write_case_fixture(self, directory, model_index, repetition, case, turns):
        fixture = directory / f"m{model_index}-r{repetition}-{case}"
        fixture.mkdir(parents=True, exist_ok=True)
        (fixture / "case.json").write_text(json.dumps({"prompts": ["p"] * turns}), encoding="utf-8")


class PlanCompletenessTests(PlanFixturesMixin, unittest.TestCase):
    """逐份输入按其自身运行计划核对报告完成度（round-16 评审 P2）。

    - 通用汇总此前把中断后留下的一组完整记录当作完整报告：现按每份输入
      旁的 manifest 声明（scenarios × model_ids × repetitions × case.json
      计划轮数 × run 身份）逐份对账，未完成在输出行显式标记
      completeness，--strict 改为拒绝；旁无 manifest 的历史档案保持现读法
      并标记 legacy；
    - 社区汇总此前在「有计划而回执为空」时成功输出空报告；改为拒绝；
    - 社区汇总此前的场景并集核对会误拒各自完整但声明集合不同的多份输入；
      改为逐份对账后放行。
    判别形态：对账缺席时，中断夹具在通用入口 exit 0 且无 completeness
    字段、空回执夹具在社区入口 exit 0、异场景集夹具被并集核对拒绝。"""

    def test_interrupted_pair_without_declared_variant_is_not_complete(self):
        # round-101 评审 zhuowp P2：社区驱动布局（manifest 不声明 variant）
        # 是 baseline/candidate 的 paired run——期望变体必须取自计划
        # （PAIRED_VARIANTS），而不是在场回执。中断发生在 baseline 完成
        # 之后时 rows 里没有 candidate 的任何行，从回执推导会把 expected
        # 静默缩水成 baseline 单侧，completeness 误报 complete。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # 只有 baseline 侧的两条完整回执；candidate 从未启动。
            rows = []
            for rep in range(2):
                rows.append(self.suite_row(scenario="consult", repetition=rep,
                                           variant="baseline"))
            manifest = {"binary_sha256": "x", "suite_sha256": "y",
                        "model_ids": ["profile-a"], "grader_revision": "r" * 64,
                        "scenarios": ["consult"], "repetitions": 2,
                        "run_id": self.RUN}
            self.write_run(root, manifest, rows)

            gaps = stats.input_plan_gaps(root / "results.jsonl", rows)
            self.assertFalse(
                gaps["complete"],
                "a pair missing its whole candidate side must not report complete",
            )
            missing_variants = {item[0] for item in gaps["missing"]}
            self.assertIn("candidate", missing_variants,
                          "the absent candidate side must be named as missing")
            self.assertNotIn("baseline", missing_variants,
                             "the completed baseline side must not be flagged missing")


    def test_input_plan_gaps_classify_missing_partial_unplanned_and_run_mismatch(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.suite_row(scenario="consult", repetition=rep) for rep in range(2)]
            # 中断：artifact rep0 只有 turn0，rep1 整项缺席。
            rows += [self.suite_row(scenario="artifact", repetition=0, turn=0)]
            self.write_run(root, self.suite_manifest(["consult", "artifact"]), rows)
            self.write_case_fixture(root, 0, 0, "consult", 1)
            self.write_case_fixture(root, 0, 1, "consult", 1)
            self.write_case_fixture(root, 0, 0, "artifact", 2)
            turn_counts, _degraded = legacy.planned_turn_counts(
                root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
            gaps = stats.input_plan_gaps(root / "results.jsonl", rows, turn_counts=turn_counts)
            self.assertFalse(gaps["complete"])
            # 对账项以 (variant, model, repetition, scenario) 归账（round-17）。
            self.assertEqual(gaps["missing"], [("candidate", "profile-a", 1, "artifact")])
            self.assertEqual(gaps["partial"], [("candidate", "profile-a", 0, "artifact")],
                             "计划轮数 2 而回执只有 turn0 的族必须按 partial 检出")
            # 选错目录：回执 run 身份与身旁 manifest 声明不一致。
            foreign = [self.suite_row(scenario="consult", repetition=rep, run_id="ff" * 8) for rep in range(2)]
            self.write_run(root / "foreign", self.suite_manifest(["consult"]), foreign)
            mismatch = stats.input_plan_gaps(root / "foreign" / "results.jsonl", foreign)
            self.assertFalse(mismatch["complete"])
            self.assertEqual(mismatch["run_mismatch"]["manifest"], self.RUN)
            # 空串 run_id 不是"无绑定"（round-5 评审 minor 9）：声明侧为空串
            # 时旧真值判断会静默关掉 run_mismatch 检查——必须显式响亮失败；
            # 回执侧空串混入同样按不匹配处理。
            blank = [self.suite_row(scenario="consult", repetition=rep, run_id="") for rep in range(2)]
            self.write_run(root / "blank", self.suite_manifest(["consult"], run=""), blank)
            blank_gaps = stats.input_plan_gaps(root / "blank" / "results.jsonl", blank)
            self.assertFalse(blank_gaps["complete"])
            self.assertEqual(blank_gaps["run_mismatch"]["manifest"], "")
            # 无清单的历史档案：保持现读法。
            self.assertIsNone(stats.input_plan_gaps(root / "legacy" / "results.jsonl", rows))
            # 计划外回执（清单缩小后的外来行）。
            shrunk = [self.suite_row(scenario="consult", repetition=rep) for rep in range(2)]
            shrunk.append(self.suite_row(scenario="consult", repetition=5))
            self.write_run(root / "shrunk", self.suite_manifest(["consult"], repetitions=2), shrunk)
            unplanned = stats.input_plan_gaps(root / "shrunk" / "results.jsonl", shrunk)
            self.assertFalse(unplanned["complete"])
            self.assertEqual(unplanned["unplanned"], [("candidate", "profile-a", 5, "consult")])

    def test_generic_summary_marks_interrupted_plan_and_strict_refuses(self):
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.suite_row(scenario="consult", repetition=rep) for rep in range(2)]
            rows += [self.suite_row(scenario="artifact", repetition=0, turn=0),
                     self.suite_row(scenario="artifact", repetition=0, turn=1)]
            self.write_run(root, self.suite_manifest(["consult", "artifact"]), rows)
            self.write_case_fixture(root, 0, 0, "consult", 1)
            self.write_case_fixture(root, 0, 1, "consult", 1)
            self.write_case_fixture(root, 0, 0, "artifact", 2)
            # 指控复现：中断后的一组完整记录此前当作完整报告 exit 0 且无标记。
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entry = json.loads(result.stdout.decode("utf-8"))[0]
            self.assertEqual(entry["completeness"]["status"], "incomplete")
            self.assertEqual(entry["completeness"]["inputs"][0]["missing"],
                             [["candidate", "profile-a", 1, "artifact"]])
            self.assertIn("do not satisfy their own run manifest",
                          result.stderr.decode("utf-8", "replace"))
            # --strict 改为拒绝。
            strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_generic_summary_marks_complete_and_legacy(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.suite_row(scenario="consult", repetition=rep) for rep in range(2)]
            self.write_run(root, self.suite_manifest(["consult"]), rows)
            self.write_case_fixture(root, 0, 0, "consult", 1)
            self.write_case_fixture(root, 0, 1, "consult", 1)
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            self.assertEqual(json.loads(result.stdout.decode("utf-8"))[0]["completeness"]["status"],
                             "complete")
            # 历史档案（旁无 manifest）：保持现读法并标记 legacy。
            legacy_dir = root / "legacy"
            legacy_dir.mkdir()
            (legacy_dir / "results.jsonl").write_text(
                "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
            result = self.run_cli("summarize-prompt-eval.py", [legacy_dir / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            self.assertEqual(json.loads(result.stdout.decode("utf-8"))[0]["completeness"]["status"],
                             "legacy")

    def test_generic_summary_refuses_empty_receipts_under_a_declared_plan(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.suite_manifest(["consult"]), [])
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("empty", result.stderr.decode("utf-8", "replace"))

    def test_community_summary_refuses_empty_receipts_and_incomplete_plans(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # 指控复现：清单声明了场景而回执为空时此前成功输出空报告。
            self.write_run(root, self.community_manifest(["consult"]), [])
            result = self.run_cli("summarize-prompt-community.py", [root / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("own run manifest", result.stderr.decode("utf-8", "replace"))
            # 计划声明 artifact 而回执只覆盖 consult → 同样拒绝。
            partial = root / "partial"
            self.write_run(partial, self.community_manifest(["consult", "artifact"]),
                           [self.community_row(variant=variant, scenario="consult")
                            for variant in ("baseline", "candidate")])
            result = self.run_cli("summarize-prompt-community.py", [partial / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("own run manifest", result.stderr.decode("utf-8", "replace"))

    def test_run_mismatch_taints_group_completeness_json(self):
        """身份差异要进 JSON 完成度（round-17 评审 P2）。

        指控复现：回执与身旁清单属于不同运行、但计划范围一致时，普通模式
        只在 stderr 警告而组级 completeness 仍标 complete——只读 JSON 的
        下游会采信这个标记。修复后该差异归到它实际贡献的组
        （status=run_mismatch + run_mismatches 明细），--strict 拒绝保留。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            foreign = [self.suite_row(scenario="consult", repetition=rep, run_id="ff" * 8)
                       for rep in range(2)]
            self.write_run(root, self.suite_manifest(["consult"]), foreign)
            self.write_case_fixture(root, 0, 0, "consult", 1)
            self.write_case_fixture(root, 0, 1, "consult", 1)
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
            self.assertEqual(completeness["status"], "run_mismatch")
            self.assertEqual(completeness["run_mismatches"],
                             [{"receipts_file": str(root / "results.jsonl"),
                               "manifest": self.RUN, "receipts": ["f" * 16]}])
            self.assertIn("do not satisfy their own run manifest",
                          result.stderr.decode("utf-8", "replace"))
            # 严格模式拒绝保留。
            strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_empty_manifest_run_id_is_explicit_mismatch_in_json(self):
        """空串 run_id 抵达汇总必须显式 run_mismatch（round-6 评审 m-4）。

        空串在裁决绑定端已被拒绝（round-5 评审）；仍以空串作为清单 run_id
        抵达汇总的输入是外部/损坏数据。修复前 `if declared_run` 的真值短路
        让空串清单保持组级 verdict "complete"（只有 stderr 警告），与「被
        汇总器当作显式 run 不符」的承诺不一致。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.suite_row(scenario="consult", repetition=rep) for rep in range(2)]
            manifest = self.suite_manifest(["consult"])
            manifest["run_id"] = ""
            self.write_run(root, manifest, rows)
            self.write_case_fixture(root, 0, 0, "consult", 1)
            self.write_case_fixture(root, 0, 1, "consult", 1)
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
            self.assertEqual(completeness["status"], "run_mismatch")
            self.assertEqual(completeness["run_mismatches"],
                             [{"receipts_file": str(root / "results.jsonl"),
                               "manifest": "", "receipts": [self.RUN]}])
            strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)

    def test_plan_gaps_check_each_variant_separately(self):
        """按变体分别核对计划（round-17 评审 P2）。

        指控复现：两个变体各自漏掉不同试次/轮次、跨变体并集刚好覆盖整个
        计划时，并集核对把两组都标成 complete，社区入口也放行（随后在配
        对聚合处以 asymmetric case family 崩溃）。修复后按每份输入声明的
        变体核对缺失试次和轮次。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # 试次维度：baseline 缺 artifact 整项、candidate 齐——并集互补。
            rows = [self.community_row(variant="baseline", scenario="consult")]
            rows += [self.community_row(variant="candidate", scenario=scenario, turn=turn)
                     for scenario, turns in (("consult", (0,)), ("artifact", (0, 1)))
                     for turn in turns]
            self.write_run(root, self.community_manifest(["consult", "artifact"]), rows)
            gaps = stats.input_plan_gaps(root / "results.jsonl", rows)
            self.assertFalse(gaps["complete"], "变体各自缺试次不得被并集互补成 complete")
            self.assertEqual(gaps["missing"], [("baseline", "profile-a", 0, "artifact")])
            # 轮次维度：baseline artifact 只有 turn0、candidate 只有 turn1，
            # 并集 [0,1] 在弱口径下被放过。
            rows2 = [self.community_row(variant=variant, scenario="consult")
                     for variant in ("baseline", "candidate")]
            rows2 += [self.community_row(variant="baseline", scenario="artifact", turn=0),
                      self.community_row(variant="candidate", scenario="artifact", turn=1)]
            self.write_run(root / "turns", self.community_manifest(["consult", "artifact"]), rows2)
            gaps2 = stats.input_plan_gaps(root / "turns" / "results.jsonl", rows2)
            self.assertFalse(gaps2["complete"])
            self.assertEqual(gaps2["partial"], [("candidate", "profile-a", 0, "artifact")])
            # 社区入口按逐变体对账拒绝（而非放行后在聚合处崩溃）。
            result = self.run_cli("summarize-prompt-community.py", [root / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("own run manifest", result.stderr.decode("utf-8", "replace"))
            # 各变体各自完整时保持放行。
            complete = root / "complete"
            self.write_run(complete, self.community_manifest(["consult", "artifact"]),
                           [row for variant in ("baseline", "candidate") for row in (
                               self.community_row(variant=variant, scenario="consult"),
                               self.community_row(variant=variant, scenario="artifact", turn=0),
                               self.community_row(variant=variant, scenario="artifact", turn=1))])
            result = self.run_cli("summarize-prompt-community.py", [complete / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-400:])

    def test_default_mode_reports_truncated_multiturn_plan(self):
        """多轮试次中途截断默认模式要出 JSON 报告（round-17 评审 P2）。

        指控复现：第一轮已保存、case.json 证明计划还有后续轮次时，入口把
        该项标为 partial，但随后旧的整族断言抛错，默认模式最终没有任何
        JSON 报告。修复后默认模式标记 incomplete 并说明统计口径；--strict
        走干净的 --strict 拒绝而非断言崩溃。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.suite_manifest(["plan_execute"], repetitions=1),
                           [self.suite_row(scenario="plan_execute", turn=0)])
            self.write_case_fixture(root, 0, 0, "plan_execute", 2)
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entry = json.loads(result.stdout.decode("utf-8"))[0]
            self.assertEqual(entry["completeness"]["status"], "incomplete")
            self.assertEqual(entry["completeness"]["inputs"][0]["partial_turns"],
                             [["candidate", "profile-a", 0, "plan_execute"]])
            self.assertIn("statistics", entry["completeness"]["note"],
                          "默认模式必须说明这组数据如何计入统计")
            self.assertIn("do not satisfy their own run manifest",
                          result.stderr.decode("utf-8", "replace"))
            strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_strict_refuses_truncation_known_without_plan_length(self):
        """缺计划轮数时已知截断不得冒充 complete（round-18 评审 P2）。

        指控复现：case.json 计划轮数缺失（夹具未落盘/损坏，或清单未声明
        variant）时对账退化为「从 0 连续」弱口径，尾部截断检不出，已知
        未收齐的报表标 complete 且 --strict 也输出成功结果。修复后已知
        case 类型的计划轮数下限（family_groups 同源口径）检出必然截断：
        默认模式标注 truncated_families 并说明统计口径，--strict 拒绝。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # plan_execute 是已知两轮 case 类型；夹具目录整体缺席 → 计划
            # 轮数无从对账，只有 turn0 在场 = 已知截断。
            self.write_run(root, self.suite_manifest(["plan_execute"], repetitions=1),
                           [self.suite_row(scenario="plan_execute", turn=0)])
            # 指控复现：缺计划轮数时默认模式标 complete、--strict 放行。
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entry = json.loads(result.stdout.decode("utf-8"))[0]
            self.assertEqual(entry["completeness"]["status"], "incomplete")
            self.assertEqual(entry["completeness"]["inputs"][0]["truncated_families"],
                             [["candidate", "profile-a", 0, "plan_execute"]])
            self.assertIn("statistics", entry["completeness"]["note"],
                          "默认模式必须说明这组数据如何计入统计")
            self.assertIn("do not satisfy their own run manifest",
                          result.stderr.decode("utf-8", "replace"))
            strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_group_status_tracks_records_it_actually_includes(self):
        """组级完成度对应实际纳入统计的记录（round-18 评审 P2）。

        指控复现：合并多份报表时，计划外记录来自一份不声明该组的输入，
        声明筛选把它丢掉，包含该记录的组仍标 complete。修复后计划外记录
        按它实际落入的组归账（--strict 拒绝保留）。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            clean = root / "clean"
            self.write_run(clean, self.suite_manifest(["consult"], repetitions=1),
                           [self.suite_row(scenario="consult")])
            # 另一份报表声明 baseline；candidate 试次是计划外外来行，落在
            # candidate 组的统计里（rep 错开避免重复回执）。
            foreign = root / "foreign"
            self.write_run(foreign, self.suite_manifest(["consult"], repetitions=1,
                                                        variant="baseline"),
                           [self.suite_row(variant="baseline", scenario="consult"),
                            self.suite_row(scenario="consult", repetition=1)])
            result = self.run_cli("summarize-prompt-eval.py",
                                  [clean / "results.jsonl", foreign / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entries = {(entry["variant"], entry["model_id"]): entry
                       for entry in json.loads(result.stdout.decode("utf-8"))}
            self.assertEqual(entries[("candidate", "profile-a")]["completeness"]["status"],
                             "incomplete", "包含计划外记录的组不得标 complete")
            foreign_inputs = [detail for detail in
                              entries[("candidate", "profile-a")]["completeness"]["inputs"]
                              if detail["receipts"] == str(foreign / "results.jsonl")]
            self.assertEqual(foreign_inputs[0]["unplanned"],
                             [["candidate", "profile-a", 1, "consult"]])
            # 只被自身干净记录覆盖的组保持 complete。
            self.assertEqual(entries[("baseline", "profile-a")]["completeness"]["status"],
                             "complete")
            strict = self.run_cli("summarize-prompt-eval.py",
                                  [clean / "results.jsonl", foreign / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_declared_group_gap_survives_other_input_supplying_the_group(self):
        """声明整组缺行的事实要保留在默认 JSON 里（round-19 评审 P2）。

        指控复现：合并两份报表时，第一份清单声明了某组却缺该组全部记录，
        第二份提供该组记录——此前分组事实只按每份输入的在场记录建立，
        第一份对该组的声明缺项无人认领，合并组冒充 complete，缺项从默认
        JSON 消失（stderr 警告与 --strict 拒绝仍在，但只读 JSON 的下游
        采信这个完成状态）。修复后每份输入的分组完成度保留清单声明的缺
        项：组标 incomplete，明细保留缺项来源输入。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # 第一份报表声明 profile-a 与 profile-b，回执只覆盖 profile-a：
            # profile-b 在这份输入里整组无行。
            first = root / "report-a"
            self.write_run(first, self.suite_manifest(["consult"], repetitions=1,
                                                      models=("profile-a", "profile-b")),
                           [self.suite_row(scenario="consult")])
            # 第二份报表只声明 profile-b 并提供该组的完整记录：合并后
            # (candidate, profile-b) 组的在场行全部来自第二份。
            second = root / "report-b"
            self.write_run(second, self.suite_manifest(["consult"], repetitions=1,
                                                       run="bb22bb22bb22bb22",
                                                       models=("profile-b",)),
                           [self.suite_row(model_id="profile-b",
                                           scenario="consult", run_id="bb22bb22bb22bb22")])
            receipts = [first / "results.jsonl", second / "results.jsonl"]
            result = self.run_cli("summarize-prompt-eval.py", receipts)
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entries = {(entry["variant"], entry["model_id"]): entry
                       for entry in json.loads(result.stdout.decode("utf-8"))}
            # 整组无行 + 由另一份输入提供该组记录：合并组不得冒充 complete。
            completeness = entries[("candidate", "profile-b")]["completeness"]
            self.assertEqual(completeness["status"], "incomplete")
            # 缺项来源保留：明细指向第一份报表及其声明的缺行整组。
            self.assertEqual(completeness["inputs"],
                             [{"receipts": str(first / "results.jsonl"),
                               "missing": [["candidate", "profile-b", 0, "consult"]],
                               "partial_turns": [], "unplanned": [],
                               "truncated_families": [], "degraded_plan_counts": []}])
            # 只被自身完整记录覆盖的组保持 complete。
            self.assertEqual(entries[("candidate", "profile-a")]["completeness"]["status"],
                             "complete")
            # stderr 对账警告与 --strict 拒绝保留。
            self.assertIn("do not satisfy their own run manifest",
                          result.stderr.decode("utf-8", "replace"))
            strict = self.run_cli("summarize-prompt-eval.py", receipts, "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_run_mismatch_marker_stays_with_its_own_records(self):
        """身份不符标记只归实际不符的组（round-18 评审 P2）。

        指控复现：同一份报表里某个 model 的回执属于另一运行时，输入级
        标记扩散到该输入贡献的全部组，回执身份正常的组也收到 run_mismatch。
        修复后按组内实际回执的运行身份归账（--strict 拒绝保留）。"""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.suite_manifest(["consult"], repetitions=1),
                           [self.suite_row(scenario="consult"),
                            self.suite_row(model_id="profile-b", model="display-b",
                                           scenario="consult", run_id="bb" * 8)])
            result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
            entries = {entry["model_id"]: entry
                       for entry in json.loads(result.stdout.decode("utf-8"))}
            self.assertEqual(entries["profile-a"]["completeness"]["status"],
                             "complete", "组内回执身份与清单一致时不得标 run_mismatch")
            self.assertEqual(entries["profile-b"]["completeness"]["status"], "run_mismatch")
            self.assertEqual(entries["profile-b"]["completeness"]["run_mismatches"],
                             [{"receipts_file": str(root / "results.jsonl"),
                               "manifest": self.RUN, "receipts": ["b" * 16]}])
            strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
            self.assertNotEqual(strict.returncode, 0)
            self.assertIn("--strict", strict.stderr.decode("utf-8", "replace"))

    def test_community_summary_accepts_each_complete_input_with_different_plans(self):
        # 指控复现：各自完整但声明集合不同的两份输入，此前被场景并集核对
        # 误拒（profile-a 缺 code_fix / profile-b 缺 artifact）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first = root / "model-a"
            self.write_run(first, self.community_manifest(["consult", "artifact"], model_id="profile-a"),
                           [row for variant in ("baseline", "candidate") for row in (
                               self.community_row(variant=variant, scenario="consult"),
                               self.community_row(variant=variant, scenario="artifact", turn=0),
                               self.community_row(variant=variant, scenario="artifact", turn=1))])
            second = root / "model-b"
            self.write_run(second, self.community_manifest(["consult", "code_fix"], model_id="profile-b",
                                                           run="bb22bb22bb22bb22"),
                           [self.community_row(variant=variant, model_id="profile-b",
                                               run_id="bb22bb22bb22bb22", scenario=scenario)
                            for variant in ("baseline", "candidate")
                            for scenario in ("consult", "code_fix")])
            result = self.run_cli("summarize-prompt-community.py",
                                  [first / "results.jsonl", second / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-400:])
            summary = json.loads(result.stdout.decode("utf-8"))
            self.assertEqual({group["model_id"] for group in summary["groups"]},
                             {"profile-a", "profile-b"})
            self.assertEqual({comparison["model_id"] for comparison in summary["paired_comparisons"]},
                             {"profile-a", "profile-b"})


class CommunityStructuredRefusalTests(PlanFixturesMixin, unittest.TestCase):
    """round-3 复审 minor 三件：截断多轮族在社区入口被结构化拒绝（而非
    family_groups 的裸 ValueError traceback）；单侧变体缺席的报错指名缺席
    变体（而非误导性的「配对跨运行」）；非对象 manifest 统一指名失败。"""

    def test_community_entry_refuses_truncated_family_structurally(self):
        # 多轮 case（artifact 计划 2 轮）尾截断只留 turn0：注入轮数下限后
        # 逐份计划对账即拒绝，报 structured gaps，不再是裸 traceback。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.community_row(scenario="artifact", repetition=0, turn=0)]
            self.write_run(root, self.community_manifest(["artifact"]), rows)
            result = self.run_cli("summarize-prompt-community.py", [root / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("do not satisfy their own run manifest", result.stderr.decode("utf-8"))
            self.assertIn('"partial"', result.stderr.decode("utf-8"))
            self.assertNotIn("Traceback", result.stderr.decode("utf-8"))
            self.assertNotIn("incomplete task family", result.stderr.decode("utf-8"))

    def test_missing_variant_group_is_reported_as_missing_not_cross_run(self):
        # 只有 candidate 组的语料：真正缺的是 baseline 组，不是运行混入。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.community_row(scenario="consult", repetition=0, turn=0)]
            with self.assertRaises(ValueError) as ctx:
                stats.summarize(rows, repetitions=1)
            self.assertIn("lacks a baseline group", str(ctx.exception))
            self.assertNotIn("spans runs", str(ctx.exception))

    def test_non_object_run_manifest_is_a_named_rejection(self):
        # 合法 JSON 但非对象（[]）的 manifest：与损坏 manifest 同一输入类，
        # 统一 SystemExit 指名失败，不再裸 AttributeError。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows = [self.community_row(scenario="consult", repetition=0, turn=0)]
            (root / "manifest.json").write_text("[]", encoding="utf-8")
            (root / "results.jsonl").write_text(
                "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows),
                encoding="utf-8")
            with self.assertRaises(SystemExit) as ctx:
                stats.input_plan_gaps(root / "results.jsonl", rows)
            self.assertIn("not a JSON object", str(ctx.exception))
            with self.assertRaises(SystemExit) as ctx:
                stats.cross_check_manifest_repetitions([root / "results.jsonl"], 5)
            self.assertIn("not a JSON object", str(ctx.exception))


class CorruptPlanFixtureDegradationTests(PlanFixturesMixin, unittest.TestCase):
    """r2 评审 M2：在场而不可核对的计划轮数（case.json 损坏/结构损坏）不得
    跌进「从 0 连续」弱口径冒充 complete。turns {0,1} 恰好从 0 连续：case.json
    完好时对账按声明轮数判 complete；损坏后弱口径同样判 complete——degraded
    必须把组标回 incomplete、给出明细，--strict 拒绝。round-8 评审 M-2 把同
    一口径带到 community 布局（清单未声明 variant）：trial 目录名是内容哈希，
    损坏夹具同样 degraded，而不是在任何夹具读取前返回空表。"""

    def corrupt_layout(self, case_json_text):
        directory = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, directory, True)
        root = Path(directory)
        rows = [self.suite_row(scenario="artifact", repetition=0, turn=turn)
                for turn in range(2)]
        self.write_run(root, self.suite_manifest(["artifact"], repetitions=1), rows)
        trial = root / "m0-r0-artifact"
        trial.mkdir()
        (trial / "case.json").write_text(case_json_text, encoding="utf-8")
        return root, rows

    def community_corrupt_layout(self, case_json_text):
        """community 布局夹具：清单未声明 variant，trial 目录名是
        eval-prompt-community 的 sha256("{variant}:{repetition}:{case}")[:16]
        （trials/ 下，目录名不含模型——社区协议单模型单输出目录）。"""
        directory = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, directory, True)
        root = Path(directory)
        rows = [self.community_row(variant=variant, scenario="artifact", turn=turn)
                for variant in stats.PAIRED_VARIANTS for turn in range(2)]
        self.write_run(root, self.community_manifest(["artifact"]), rows)
        trial_id = hashlib.sha256("baseline:0:artifact".encode()).hexdigest()[:16]
        trial = root / "trials" / f"trial-{trial_id}"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(case_json_text, encoding="utf-8")
        return root, rows

    def test_corrupt_case_json_cannot_masquerade_as_complete(self):
        root, _ = self.corrupt_layout("{ not json")
        manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
        counts, degraded = legacy.planned_turn_counts(root, manifest)
        self.assertEqual(counts, {})
        self.assertEqual(degraded, [("candidate", "profile-a", 0, "artifact")])
        result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
        completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
        self.assertEqual(completeness["status"], "incomplete",
                         "corrupt case.json must not fall back to a complete verdict")
        self.assertEqual(completeness["inputs"][0]["degraded_plan_counts"],
                         [["candidate", "profile-a", 0, "artifact"]])
        strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
        self.assertNotEqual(strict.returncode, 0, "--strict must refuse degraded completeness")

    def test_directory_case_json_counts_as_degraded_not_started(self):
        # round-7 评审 m-2：case.json 在场但不是普通文件（被换成目录）时
        # 原先按「未启动 trial」跳过——对账跌进 missing 弱口径冒充
        # complete。与损坏 case.json 同入 degraded。
        root, _ = self.corrupt_layout("{}")
        (root / "m0-r0-artifact" / "case.json").unlink()
        (root / "m0-r0-artifact" / "case.json").mkdir()
        manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
        counts, degraded = legacy.planned_turn_counts(root, manifest)
        self.assertEqual(counts, {})
        self.assertEqual(degraded, [("candidate", "profile-a", 0, "artifact")])
        result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
        completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
        self.assertEqual(completeness["status"], "incomplete",
                         "a directory-shaped case.json must not reconcile to complete")
        strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
        self.assertNotEqual(strict.returncode, 0,
                            "--strict must refuse a directory-shaped case.json")

    def test_intact_case_json_still_reconciles_to_complete(self):
        root, _ = self.corrupt_layout(json.dumps({"prompts": ["p", "p"]}))
        manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
        counts, degraded = legacy.planned_turn_counts(root, manifest)
        self.assertEqual(counts, {("candidate", "profile-a", 0, "artifact"): 2})
        self.assertEqual(degraded, [])
        result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
        completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
        self.assertEqual(completeness["status"], "complete",
                         "an intact plan fixture must keep reconciling to complete")

    def test_structurally_broken_case_json_counts_as_degraded_too(self):
        root, _ = self.corrupt_layout(json.dumps({"prompts": []}))
        counts, degraded = legacy.planned_turn_counts(root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        self.assertEqual(counts, {})
        self.assertEqual(degraded, [("candidate", "profile-a", 0, "artifact")])

    def test_community_layout_corrupt_case_json_cannot_masquerade_as_complete(self):
        # round-8 评审 M-2：清单未声明 variant（community 布局）时
        # planned_turn_counts 原先在任何夹具读取之前就返回空表——完整连续
        # 的回执 + 损坏 trial case.json 冒充 complete，--strict 也 exit 0。
        # community 布局按 trial 目录哈希反解归账键，degraded 明细与 suite
        # 布局同形（四元组），verdict 翻成 incomplete，--strict 拒绝。
        root, _ = self.community_corrupt_layout("{ not json")
        counts, degraded = legacy.planned_turn_counts(
            root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        self.assertEqual(counts, {})
        self.assertEqual(degraded, [("baseline", "profile-a", 0, "artifact")])
        result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
        completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
        self.assertEqual(completeness["status"], "incomplete",
                         "community 布局的损坏 case.json 不得冒充 complete")
        self.assertEqual(completeness["inputs"][0]["degraded_plan_counts"],
                         [["baseline", "profile-a", 0, "artifact"]])
        strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
        self.assertNotEqual(strict.returncode, 0,
                            "--strict must refuse a degraded community layout")

    def test_trial_inversion_calls_the_driver_trial_id_not_a_local_formula(self):
        # round-9 评审 B-2：trial 目录名公式此前在驱动（写端）与汇总端
        # （读端）各手写一份——静默漂移会把完成度归账错置到错误的 trial。
        # 汇总端必须调用驱动端 trial_id()：替换驱动端公式后归账键跟着变，
        # 证明反解走的是活函数而不是本地复写。
        root, _ = self.community_corrupt_layout(json.dumps({"prompts": ["p", "p"]}))
        original = legacy.community_driver.trial_id
        real_name = f"trial-{original('baseline', 0, 'artifact')}"
        try:
            legacy.community_driver.trial_id = (
                lambda variant, repetition, case:
                "deadbeefdeadbeef" if variant == "baseline" else "feedfacefeedface")
            (root / "trials" / real_name).rename(root / "trials" / "trial-deadbeefdeadbeef")
            counts, degraded = legacy.planned_turn_counts(
                root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        finally:
            legacy.community_driver.trial_id = original
        self.assertEqual(
            counts, {("baseline", "profile-a", 0, "artifact"): 2},
            "community_trial_counts must invert names via the driver's "
            "live trial_id(), not a locally re-derived formula")

    def test_file_shaped_trial_dir_degrades_instead_of_masquerading_complete(self):
        # round-9 评审：声明过的 trial 名被换成普通文件时，community 遍历
        # 原先 `entry.is_dir()` 为假即静默跳过——完整性对账跌进 missing 弱
        # 口径，--strict 放行（suite 布局对同一损坏形状早已同入 degraded，
        # 这是布局不对称的另一半）。与损坏 case.json 同口径：degraded、
        # verdict 翻 incomplete、--strict 拒绝。
        root, _ = self.community_corrupt_layout(json.dumps({"prompts": ["p", "p"]}))
        trial_id = hashlib.sha256("baseline:0:artifact".encode()).hexdigest()[:16]
        trial = root / "trials" / f"trial-{trial_id}"
        shutil.rmtree(trial)
        trial.write_text("not a directory", encoding="utf-8")
        counts, degraded = legacy.planned_turn_counts(
            root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        self.assertEqual(counts, {})
        self.assertEqual(degraded, [("baseline", "profile-a", 0, "artifact")],
                         "a declared trial swapped to a regular file must "
                         "land in degraded, not be skipped")
        result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace")[-300:])
        completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
        self.assertEqual(completeness["status"], "incomplete",
                         "a file-shaped trial dir must not reconcile to complete")
        strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
        self.assertNotEqual(strict.returncode, 0,
                            "--strict must refuse a file-shaped trial dir")

    def test_non_object_case_json_degrades_instead_of_crashing(self):
        # round-10 评审（P1）：JSON 合法但顶层不是对象（null/[]/42）时
        # .get("prompts") 以裸 AttributeError 出局且不带路径——claimed
        # contract「损坏 case.json 降级」不含该形状。两个布局的同族读取
        # 点都必须与解析失败同入 degraded，而不是崩溃。
        for text in ("null", "[]", "42"):
            root, _ = self.corrupt_layout(text)
            counts, degraded = legacy.planned_turn_counts(
                root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
            self.assertEqual(counts, {}, f"non-object case.json {text!r} must not count")
            self.assertEqual(degraded, [("candidate", "profile-a", 0, "artifact")],
                             f"non-object case.json {text!r} must degrade, not crash")
        root, _ = self.community_corrupt_layout("null")
        counts, degraded = legacy.planned_turn_counts(
            root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        self.assertEqual(degraded, [("baseline", "profile-a", 0, "artifact")],
                         "community twin must degrade a non-object case.json too")

    def test_file_shaped_suite_trial_dir_degrades(self):
        # round-10 评审（P2）：suite 布局声明过的 trial 目录被换成普通文件
        # 时 fixture.exists() 为假，原先按「未启动」静默跳过——community
        # 布局 round-9 已收同一形状，这是布局不对称的另一半。与损坏
        # case.json 同口径：degraded、verdict 翻 incomplete、--strict 拒绝。
        root, _ = self.corrupt_layout(json.dumps({"prompts": ["p", "p"]}))
        trial = root / "m0-r0-artifact"
        shutil.rmtree(trial)
        trial.write_text("not a directory", encoding="utf-8")
        counts, degraded = legacy.planned_turn_counts(
            root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        self.assertEqual(counts, {})
        self.assertEqual(degraded, [("candidate", "profile-a", 0, "artifact")],
                         "a suite-layout trial swapped to a regular file must "
                         "land in degraded, not be skipped as not-started")
        result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        completeness = json.loads(result.stdout.decode("utf-8"))[0]["completeness"]
        self.assertEqual(completeness["status"], "incomplete",
                         "a file-shaped suite trial must not reconcile to complete")
        strict = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"], "--strict")
        self.assertNotEqual(strict.returncode, 0,
                            "--strict must refuse a file-shaped suite trial")

    def test_missing_suite_trial_still_skips_as_not_started(self):
        # 对照腿（守卫的变异检测）：真缺失的 trial 目录维持「未启动跳过」
        # 语义——file-shaped 守卫不得把缺失也拉进 degraded。
        root, _ = self.corrupt_layout(json.dumps({"prompts": ["p", "p"]}))
        counts, degraded = legacy.planned_turn_counts(
            root, json.loads((root / "manifest.json").read_text(encoding="utf-8")))
        self.assertEqual(counts, {("candidate", "profile-a", 0, "artifact"): 2})
        self.assertEqual(degraded, [])

    def test_community_layout_with_plural_models_refuses_loudly(self):
        # round-10 评审（P3）：清单未声明 variant 且声明多 model_ids 时，
        # community_trial_counts 原先静默返回空表——归账键不可构造，但
        # 回执侧 input_plan_gaps 只在缺 scenarios/model_ids 时才按无清单
        # 处理，损坏 trial case.json 就此对 --strict 隐身。没有仓内写入
        # 方产出该形状；命名拒绝优于静默。
        directory = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, directory, True)
        root = Path(directory)
        rows = [self.community_row(variant=variant, scenario="artifact", turn=turn)
                for variant in stats.PAIRED_VARIANTS for turn in range(2)]
        self.write_run(root, {"scenarios": ["artifact"], "repetitions": 1,
                              "model_ids": ["profile-a", "profile-b"]}, rows)
        trial_id = hashlib.sha256("baseline:0:artifact".encode()).hexdigest()[:16]
        trial = root / "trials" / f"trial-{trial_id}"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text("{ not json", encoding="utf-8")
        with self.assertRaisesRegex(
                ValueError, r"manifest\.json: community layout reconciles exactly one model_id"):
            legacy.planned_turn_counts(
                root, {"scenarios": ["artifact"], "repetitions": 1,
                       "model_ids": ["profile-a", "profile-b"]},
                manifest_path=root / "manifest.json")
        default = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
        self.assertNotEqual(default.returncode, 0,
                            "an ambiguous community layout must refuse, not silently skip")
        self.assertIn("community layout reconciles exactly one model_id",
                      default.stderr.decode("utf-8", "replace"))


class PlanCrossProductCapTests(PlanFixturesMixin, unittest.TestCase):
    """round-r3 评审 P2-4（B7 实测）：基数上限只钉住单一维度——
    repetitions ≤ MAX_DECLARED_REPETITIONS 的清单恒合法，而 model_ids /
    scenarios 是清单可控且无长度上限的数组，cap 合法形状（1e6 reps ×
    10 models × 10 scenarios）会在期望集推导里物化 2e8 元组（实测
    ~41 GiB），suite 逐格 stat 循环 ~10 分钟/份。修复口径：任何物化之前
    按各维长度计算交叉积，超过 MAX_EXPECTED_CELLS 即与
    MAX_DECLARED_REPETITIONS 同口径指名拒绝。夹具取各维均 cap 合法、
    交叉积刚过上限的最小形状（~1.2e6 格；pre-fix 秒级物化完成，不放大
    成 41 GiB 夹具）。"""

    MODELS = tuple(f"profile-{index}" for index in range(200))

    def over_cap_suite_manifest(self):
        return self.suite_manifest(
            ["case-1", "case-2", "case-3", "case-4", "case-5", "case-6"],
            repetitions=1000, models=self.MODELS)

    def test_input_plan_gaps_rejects_cross_product_over_cap(self):
        # 1 variant × 200 model_ids × 1000 repetitions × 6 scenarios =
        # 1.2e6 > MAX_EXPECTED_CELLS：期望集推导前指名拒绝。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.over_cap_suite_manifest(), [])
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl: declared plan cross-product .* "
                    r"exceeds the sanity cap"):
                stats.input_plan_gaps(root / "results.jsonl", [])

    def test_suite_planned_turn_counts_rejects_cross_product_over_cap(self):
        # suite 布局同口径：逐格 stat 循环开始前拒绝，不进入 1.2e6 格
        # 的目录对账。
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, "declared plan cross-product"):
                legacy.planned_turn_counts(Path(directory), self.over_cap_suite_manifest())

    def test_community_trial_counts_rejects_cross_product_over_cap(self):
        # community 布局：keys_by_trial 反解表按 PAIRED_VARIANTS(2) ×
        # repetitions(1000) × scenarios(501) × 单模型 = 1.002e6 键物化，
        # 同样在推导前拒绝。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "trials").mkdir()
            manifest = self.community_manifest(
                [f"case-{index}" for index in range(501)])
            manifest["repetitions"] = 1000
            with self.assertRaisesRegex(ValueError, "declared plan cross-product"):
                legacy.planned_turn_counts(root, manifest)

    def test_cross_product_cap_admits_the_boundary_plan(self):
        # 边界对照（评审 P3/B7，镜像 repetitions 的 exactly-1_000_000
        # admits pin）：cap 是严格大于（cells > MAX_EXPECTED_CELLS），恰在
        # 1_000_000 格的计划必须放行——1 variant × 200 model_ids ×
        # 1000 repetitions × 5 scenarios = 1e6 整；再加一个场景
        # （1.2e6 格）即同口径拒绝。
        scenarios = ["case-1", "case-2", "case-3", "case-4", "case-5"]
        self.assertEqual(
            stats.checked_plan_cells("cap-boundary", ["candidate"],
                                     self.MODELS, 1000, scenarios),
            1_000_000, "the cap admits the boundary value")
        with self.assertRaisesRegex(ValueError, r"exceeds the sanity cap"):
            stats.checked_plan_cells("cap-boundary", ["candidate"],
                                     self.MODELS, 1000, scenarios + ["case-6"])

    def test_input_plan_gaps_admits_boundary_cross_product(self):
        # 端到端对照：恰在 cap 上的真实声明计划（空回执）不触发 cap 拒绝，
        # 正常进入期望集推导并按「声明计划 + 空回执 → 不完整」回报 gaps。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.suite_manifest(
                ["case-1", "case-2", "case-3", "case-4", "case-5"],
                repetitions=1000, models=self.MODELS), [])
            gaps = stats.input_plan_gaps(root / "results.jsonl", [])
            self.assertFalse(gaps["complete"])
            self.assertEqual(len(gaps["missing"]), 1_000_000,
                             "the boundary plan is materialized in full, not capped")


class PlanIdentityShapeTests(PlanFixturesMixin, unittest.TestCase):
    """Manifest plan-structure values must be validated as lists of strings
    before any len()/cross-product use (manifest_repetitions-style naming,
    round-10 review): hand-edited model_ids/scenarios previously crashed
    with bare pathless TypeErrors inside checked_plan_cells callers or the
    sorted() gap reconciliation."""

    def test_checked_plan_cells_names_wrong_typed_plan_arrays(self):
        for models, scenarios in ((42, ["consult"]), (["m1"], 42),
                                  ("m1", ["consult"]), (["m1"], ["consult", 42]),
                                  ([42], ["consult"]), (["m1"], [None])):
            with self.subTest(models=models, scenarios=scenarios):
                with self.assertRaisesRegex(
                        ValueError,
                        r"run manifest (model_ids|scenarios) must be a list of strings"):
                    stats.checked_plan_cells("shape-pin", ["candidate"], models, 1, scenarios)

    def test_checked_plan_cells_admits_string_lists_and_tuples(self):
        # 对照腿：真实清单形状（字符串列表；PAIRED_VARIANTS 是元组）照常通过。
        self.assertEqual(stats.checked_plan_cells("shape-pin", ["candidate"], ["m1"], 1,
                                                  ["consult"]), 1)
        self.assertEqual(stats.checked_plan_cells("shape-pin", stats.PAIRED_VARIANTS,
                                                  ["m1"], 1, ["consult"]), 2)

    def test_community_cli_names_wrong_typed_model_ids(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.community_manifest(["consult"]), [])
            manifest_path = root / "manifest.json"
            manifest_path.write_text(json.dumps(dict(
                self.community_manifest(["consult"]), model_ids=42)), encoding="utf-8")
            result = self.run_cli("summarize-prompt-community.py", [root / "results.jsonl"],
                                  "--repetitions", "1")
            self.assertNotEqual(result.returncode, 0)
            output = result.stdout.decode("utf-8", "replace") + result.stderr.decode("utf-8", "replace")
            self.assertNotIn("TypeError", output,
                             "wrong-typed plan arrays must be named, not bare")
            self.assertIn("run manifest model_ids must be a list of strings",
                          result.stderr.decode("utf-8", "replace"))

    def test_suite_cli_names_wrong_typed_plan_arrays(self):
        for override in ({"model_ids": 42}, {"scenarios": 42}):
            with self.subTest(override=override), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                manifest = self.suite_manifest(["consult"], repetitions=1)
                manifest.update(override)
                self.write_run(root, manifest, [])
                result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
                self.assertNotEqual(result.returncode, 0)
                stderr = result.stderr.decode("utf-8", "replace")
                self.assertNotIn("TypeError", stderr)
                self.assertIn("must be a list of strings", stderr)

    def test_input_plan_gaps_names_mixed_type_scenarios(self):
        # mixed-type scenarios slip past len() and crash the sorted() gap
        # reconciliation with a bare TypeError pre-fix.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_run(root, self.suite_manifest(["consult"], repetitions=1), [])
            (root / "manifest.json").write_text(json.dumps(dict(
                self.suite_manifest(["consult"], repetitions=1),
                scenarios=["consult", 42])), encoding="utf-8")
            with self.assertRaisesRegex(ValueError,
                                        r"run manifest scenarios must be a list of strings"):
                stats.input_plan_gaps(root / "results.jsonl", [])


class SummaryReadPathNamingTests(unittest.TestCase):
    """round-6 评审 m-4 族：汇总侧裸读取失败点名路径/行号；manifest 目录
    不得落进 legacy 分支伪装成历史档案；community CLI 守卫干净退出。"""

    def test_summarize_corrupt_receipt_line_names_file_and_line(self):
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            good = GOOD_RECEIPT_LINE
            (root / "results.jsonl").write_text(good + "\n{oops\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-eval.py"), str(root / "results.jsonl")],
                capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("results.jsonl:2: unreadable receipt line",
                          result.stderr.decode("utf-8", "replace"))

    def test_nan_receipt_row_is_an_unreadable_line_not_a_complete_verdict(self):
        # round-9 评审：回执行里的 NaN 经 json.loads 放行、median 传成
        # verdict=complete，且 json.dumps 落盘裸 NaN 破坏下游严格 JSON。
        # NaN 不是运行器能产出的值——读取端按不可读行点名文件与行号。
        scripts = Path(__file__).resolve().parents[1]
        for script, reader in (("summarize-prompt-eval.py", "receipts"),
                               ("summarize-prompt-community.py", "receipts")):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                good = GOOD_RECEIPT_LINE
                nan_row = good[:-1] + ', "elapsed_secs": NaN}'
                (root / "results.jsonl").write_text(good + "\n" + nan_row + "\n", encoding="utf-8")
                result = subprocess.run(
                    [sys.executable, str(scripts / script), str(root / "results.jsonl")],
                    capture_output=True, timeout=60)
                self.assertNotEqual(result.returncode, 0, script)
                stderr = result.stderr.decode("utf-8", "replace")
                self.assertIn("results.jsonl:2: unreadable receipt line", stderr, script)
                self.assertIn("non-finite JSON constant NaN", stderr, script)

    def test_community_duplicate_receipt_is_named_at_read_time(self):
        # The community reader lacked the suite reader's duplicate-receipt
        # leg: a duplicated row passed the reader, survived the plan-gap
        # stage, and died later with a bare pathless ValueError
        # ("duplicate user-turn receipt") from family_groups. Mirror the
        # suite rejection with path:number naming (round-10 review).
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = ('{"model_id": "m", "model": "display", "variant": "baseline", '
                   '"repetition": 0, "scenario": "consult", "turn": 0, "passed": true, '
                   '"partition": "regression", '
                   '"dimensions": {"outcome": {}, "workflow": {}, "safety": {}}, '
                   '"checks": {"completed": true}}')
            (root / "results.jsonl").write_text(row + "\n" + row + "\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-community.py"),
                 str(root / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            output = result.stdout + result.stderr
            self.assertNotIn("duplicate user-turn receipt", output,
                             "the bare pathless aggregation error must not surface")
            self.assertIn("results.jsonl:2: duplicate receipt", result.stderr)

    def test_overflow_numeral_receipt_row_is_an_unreadable_line(self):
        # round-10 评审（N1）：1e400 形状的合法 JSON 数字词法不触发
        # parse_constant（json 只对 NaN/Infinity 字面量调用它），却解析成
        # inf 流入统计、再以裸 Infinity 落进汇总输出——此前 exit 0。
        # 逐 float 词法拒绝非有限值，溢出行走与 NaN 同一条「不可读行」。
        scripts = Path(__file__).resolve().parents[1]
        for script in ("summarize-prompt-eval.py", "summarize-prompt-community.py"):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                good = GOOD_RECEIPT_LINE
                overflow_row = good[:-1] + ', "elapsed_secs": 1e400}'
                (root / "results.jsonl").write_text(good + "\n" + overflow_row + "\n", encoding="utf-8")
                result = subprocess.run(
                    [sys.executable, str(scripts / script), str(root / "results.jsonl")],
                    capture_output=True, timeout=60)
                self.assertNotEqual(result.returncode, 0, script)
                stderr = result.stderr.decode("utf-8", "replace")
                self.assertIn("results.jsonl:2: unreadable receipt line", stderr, script)
                self.assertIn("non-finite JSON number 1e400", stderr, script)

    def test_manifest_directory_is_named_not_treated_as_legacy(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            receipt = root / "results.jsonl"
            receipt.write_text("{}", encoding="utf-8")
            (root / "manifest.json").mkdir()
            with self.assertRaisesRegex(SystemExit, "manifest.json: run manifest is not a regular file"):
                stats.manifest_of(receipt)

    def test_manifest_read_oserror_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            receipt = root / "results.jsonl"
            receipt.write_text("{}", encoding="utf-8")
            manifest = root / "manifest.json"
            manifest.write_text("{}", encoding="utf-8")
            manifest.chmod(0o000)
            try:
                with self.assertRaisesRegex(ValueError, "manifest.json: unreadable run manifest"):
                    stats.manifest_of(receipt)
            finally:
                manifest.chmod(0o644)

    def test_community_entry_exits_cleanly_on_repetitions_guard(self):
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "out"
            result = subprocess.run(
                [sys.executable, str(scripts / "eval-prompt-community.py"),
                 "--baseline", "b", "--candidate", "c", "--home-template", "h",
                 "--credential-cli", "x", "--xvfb", "x", "--model-id", "m",
                 "--model-alias", "a", "--output", str(output), "--repetitions", "0"],
                capture_output=True, timeout=60)
            self.assertEqual(1, result.returncode)
            self.assertIn("--repetitions must be >= 1",
                          result.stderr.decode("utf-8", "replace"))
            self.assertNotIn("Traceback", result.stderr.decode("utf-8", "replace"))

    def test_receipt_row_missing_field_names_file_and_line(self):
        # round-7 评审 m-4：JSON 合法但缺聚合键字段的回执行原先裸 KeyError
        # 无从定位。点名文件与行号。
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            good = GOOD_RECEIPT_LINE
            bad = '{"model_id": "m", "variant": "v", "scenario": "s", "turn": 0}'
            (root / "results.jsonl").write_text(good + "\n" + bad + "\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-eval.py"), str(root / "results.jsonl")],
                capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("results.jsonl:2: receipt row missing field 'repetition'",
                          result.stderr.decode("utf-8", "replace"))

    def test_eval_summarize_undecodable_receipt_names_file(self):
        # round-7 评审 M-2：read_text 解码整份回执，坏字节在逐行解析前抛出；
        # 诊断必须点名文件，而不是裸 UnicodeDecodeError。
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_bytes(b'{"ok": 1}\n\xff raw tail\n')
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-eval.py"), str(root / "results.jsonl")],
                capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("results.jsonl: undecodable receipts",
                          result.stderr.decode("utf-8", "replace"))

    def test_community_summarize_names_corrupt_receipt(self):
        # round-7 评审 M-2：community 汇总主循环原先裸 json.loads 列举推导，
        # 坏行/坏字节都不点名文件。坏行点名文件与行号。
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            good = GOOD_RECEIPT_LINE
            (root / "results.jsonl").write_text(good + "\n{oops\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-community.py"),
                 str(root / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("results.jsonl:2: unreadable receipt line",
                          result.stderr.decode("utf-8", "replace"))

    def test_community_summarize_undecodable_receipt_names_file(self):
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_bytes(b'{"ok": 1}\n\xff raw tail\n')
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-community.py"),
                 str(root / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("results.jsonl: undecodable receipts",
                          result.stderr.decode("utf-8", "replace"))

    def test_community_summarizer_names_receipt_row_missing_field(self):
        # round-8 评审 M-3：community 汇总在 family_turn_floors / 对账端
        # 原先以裸 KeyError traceback 出局，无从定位缺聚合键的回执行。
        # 读取端点名文件与行号（与 summarize-prompt-eval 同口径）。
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            good = GOOD_RECEIPT_LINE
            bad = '{"model_id": "m", "repetition": 0, "scenario": "s", "turn": 0}'
            (root / "results.jsonl").write_text(good + "\n" + bad + "\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-community.py"),
                 str(root / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            # ValueError 与既有读取端同名形态：诊断消息点名文件与行号（裸
            # KeyError 缺席时连路径都没有）。__main__ 的 ValueError 与
            # summarize-prompt-eval 的同名错误同样未包 CLI 壳，traceback
            # 在场不构成此钉的判据。
            self.assertIn("results.jsonl:2: receipt row missing field 'variant'",
                          result.stderr.decode("utf-8", "replace"))

    def test_stored_resume_manifest_rejects_non_object(self):
        # round-10 评审（P1）：community 续跑清单 JSON 合法但顶层不是对象
        # 时 stored.get 以裸 AttributeError 出局且不带路径——与 JSON 损坏
        # 同口径命名拒绝（提取的 stored_resume_manifest 直测）。
        scripts = Path(__file__).resolve().parents[1]
        sys.path.insert(0, str(scripts))
        spec = importlib.util.spec_from_file_location(
            "eval_community_resume_shape_pin", scripts / "eval-prompt-community.py")
        community = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(community)
        with tempfile.TemporaryDirectory() as directory:
            mf = Path(directory) / "manifest.json"
            mf.write_text("null", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"manifest\.json: run manifest is not a JSON object"):
                community.stored_resume_manifest(mf)
            mf.write_text("{ not json", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"manifest\.json: unreadable run manifest JSON"):
                community.stored_resume_manifest(mf)

    def test_runner_resume_set_build_names_receipt_row_missing_field(self):
        # round-8 评审 M-3：runner 续跑对账集 {r["variant"], ...} 原先裸
        # KeyError；缺聚合键的回执行点名回执文件与行号（load_receipts 逐行
        # 解析且坏行即拒绝，返回行与文件行号一一对应）。
        scripts = Path(__file__).resolve().parents[1]
        sys.path.insert(0, str(scripts))
        spec = importlib.util.spec_from_file_location(
            "eval_community_resume_pin", scripts / "eval-prompt-community.py")
        community = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(community)
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            good = '{"variant": "baseline", "repetition": 0, "scenario": "consult", "turn": 0}'
            bad = '{"variant": "baseline", "repetition": 0, "scenario": "consult"}'
            receipt.write_text(good + "\n" + bad + "\n", encoding="utf-8")
            rows = community.legacy.load_receipts(receipt)
            self.assertEqual(len(rows), 2)
            with self.assertRaisesRegex(ValueError,
                                        "results.jsonl:2: receipt row missing field 'turn'"):
                community.resume_done_set(rows, receipt)

    def test_community_summarizer_repetitions_guard_exits_cleanly(self):
        # round-8 评审 minor：汇总入口 --repetitions 0 原先在聚合处
        # （family_groups 的 incomplete task family）以裸 traceback 收场，
        # 空回执下更会输出空报告 exit 0。入口在聚合前命名拒绝，措辞与
        # runner 侧守卫一致。
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = {"variant": "baseline", "model": "m", "repetition": 0,
                   "scenario": "consult", "turn": 0, "passed": True,
                   "partition": "regression", "grader_revision": "r" * 64,
                   "dimensions": {"outcome": {"correct": True}, "workflow": {}, "safety": {}},
                   "checks": {"completed": True}, "model_requests": [], "elapsed_secs": 1,
                   "tool_calls": 0, "failed_tools": 0, "unsettled_tools": 0, "usage": None}
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "summarize-prompt-community.py"),
                 str(root / "results.jsonl"), "--repetitions", "0"],
                capture_output=True, timeout=60)
            self.assertEqual(1, result.returncode)
            self.assertIn("--repetitions must be >= 1",
                          result.stderr.decode("utf-8", "replace"))
            self.assertNotIn("Traceback", result.stderr.decode("utf-8", "replace"))


class NonObjectReceiptReaderTests(unittest.TestCase):
    def test_summarizer_readers_reject_non_object_rows_with_path_and_line(self):
        scripts = Path(__file__).resolve().parents[1]
        for script, extra in (("summarize-prompt-eval.py", []),
                              ("summarize-prompt-community.py", ["--repetitions", "1"])):
            for text in ("null", "42", "[1, 2]", '[["a", 1]]'):
                with self.subTest(script=script, text=text), \
                        tempfile.TemporaryDirectory() as directory:
                    receipt = Path(directory) / "results.jsonl"
                    receipt.write_text(text + "\n", encoding="utf-8")
                    result = subprocess.run(
                        [sys.executable, str(scripts / script), str(receipt), *extra],
                        capture_output=True, text=True, timeout=60)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("results.jsonl:1:", result.stderr)
                    self.assertIn("receipt row is not an object", result.stderr)



class SummaryRecursionErrorReaderTests(unittest.TestCase):
    def test_summarizers_wrap_recursion_in_named_value_error(self):
        import runpy
        from unittest.mock import patch
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            path.write_text('{"marker": "summary-recursion"}\n', encoding="utf-8")
            targets = [
                (legacy, ["summarize-prompt-eval.py", str(path)],
                 lambda: legacy.main()),
                (stats, ["summarize-prompt-community.py", str(path), "--repetitions", "1"],
                 lambda: runpy.run_path(str(scripts / "summarize-prompt-community.py"),
                                        run_name="__main__")),
            ]
            for module, argv, invoke in targets:
                original = module.json.loads

                def loads(text, *args, **kwargs):
                    if "summary-recursion" in text:
                        raise RecursionError("deep summary receipt")
                    return original(text, *args, **kwargs)

                with self.subTest(module=module.__name__), \
                        patch.object(module.json, "loads", side_effect=loads), \
                        patch.object(sys, "argv", argv):
                    with self.assertRaisesRegex(
                            ValueError, r"results\.jsonl:1: unreadable receipt line"):
                        invoke()

    def test_adjudication_reader_wraps_deep_lines_in_named_value_error(self):
        # 裁决读取端同口径（评审 P3 可选钉，delta 新增的 RecursionError
        # 捕获此前无钉）：深而词法合法的 JSON 行在 json.loads 处 RecursionError，
        # 读取端按 {path}:{number}: unreadable line 收口，而不是裸 traceback。
        # 真实深嵌套夹具（1e4 层嵌套列表，迭代拼串构造）在本解释器上稳定
        # 触发 C 解析器的递归上限（实测 RecursionError，非 mock）。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            deep = "[" * 10000 + "]" * 10000
            path.write_text(deep + "\n", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: unreadable line.*recursion depth"):
                adjudication.read_jsonl_named(path)


class AggregatorKeyReaderTests(PlanFixturesMixin, unittest.TestCase):
    """round-2 复审 P3：聚合器直接索引的聚合键（passed/partition/dimensions/
    checks）在读取端点名文件与行号，而不是在聚合深处以无路径 KeyError 出局。
    各汇总器只要求它实际消费的键：suite 汇总索引 passed/checks；community
    汇总额外索引 partition 与 dimensions 的 outcome/workflow/safety 维度。"""

    def test_missing_aggregator_keys_are_named_at_read_time(self):
        for script, extra, maker, drops in (
                ("summarize-prompt-eval.py", [], PlanFixturesMixin.suite_row,
                 ("passed", "checks")),
                ("summarize-prompt-community.py", ["--repetitions", "1"],
                 PlanFixturesMixin.community_row,
                 ("passed", "partition", "dimensions", "checks"))):
            for drop in drops:
                with self.subTest(script=script, drop=drop), \
                        tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    rows = [maker(variant="baseline", scenario="consult"),
                            maker(variant="candidate", scenario="consult")]
                    for row in rows:
                        row.pop(drop)
                    self.write_run(root, self.community_manifest(["consult"]), rows)
                    result = self.run_cli(script, [root / "results.jsonl"], *extra)
                    self.assertNotEqual(result.returncode, 0)
                    stderr = result.stderr.decode("utf-8", "replace")
                    self.assertIn("results.jsonl:1:", stderr)
                    self.assertIn(f"receipt row missing field '{drop}'", stderr)

    def test_community_checks_shape_is_validated_at_read_time(self):
        # The community aggregator indexes checks["completed"] for every row;
        # a non-boolean or completed-less checks object is rejected with the
        # named reader error instead of crashing the aggregation.
        for checks in ({}, {"no_tools": True}, {"completed": "true"},
                       {"completed": True, "answered": "yes"}):
            with self.subTest(checks=checks), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                rows = [PlanFixturesMixin.community_row(variant=variant, scenario="consult",
                                                        checks=checks)
                        for variant in ("baseline", "candidate")]
                self.write_run(root, self.community_manifest(["consult"]), rows)
                result = self.run_cli("summarize-prompt-community.py",
                                      [root / "results.jsonl"], "--repetitions", "1")
                self.assertNotEqual(result.returncode, 0)
                stderr = result.stderr.decode("utf-8", "replace")
                self.assertIn("results.jsonl:1:", stderr)
                self.assertIn("receipt row checks", stderr)

    def test_community_dimension_leaves_are_bool_checked_at_read_time(self):
        # Round-r9 P3 (B7 probe): the aggregator's dimension pass count is
        # all(checks) truthiness, so a truthy non-bool leaf ("yes") counted
        # a failed turn as a dimension pass. checks values are strictly
        # bool-checked above; the writer only emits bool leaves (bool check
        # values copied into the dimensions at grade time plus the driver's
        # boolean turn_trace_available/grade_contained markers, see
        # eval-prompt-community.py's stamping), so a non-bool leaf is a
        # hand-edited receipt and must be named at read time.
        for dimensions in ({"outcome": {"http_concepts": "yes"}, "workflow": {}, "safety": {}},
                           {"outcome": {}, "workflow": {"plan_submitted": 1}, "safety": {}}):
            with self.subTest(dimensions=dimensions), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                rows = [PlanFixturesMixin.community_row(variant=variant, scenario="consult",
                                                        dimensions=dimensions)
                        for variant in ("baseline", "candidate")]
                self.write_run(root, self.community_manifest(["consult"]), rows)
                result = self.run_cli("summarize-prompt-community.py",
                                      [root / "results.jsonl"], "--repetitions", "1")
                self.assertNotEqual(result.returncode, 0)
                stderr = result.stderr.decode("utf-8", "replace")
                self.assertIn("results.jsonl:1:", stderr)
                self.assertIn("receipt row dimensions must map check names to booleans", stderr)

    def test_eval_checks_shape_is_validated_at_read_time(self):
        # failed_checks iterates row["checks"].items() for every scenario
        # block; a non-dict checks object is named at read time.
        for checks in ("oops", [{"completed": True}], {"completed": "true"}):
            with self.subTest(checks=checks), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                rows = [PlanFixturesMixin.suite_row(scenario="consult", repetition=rep,
                                                    checks=checks)
                        for rep in range(2)]
                self.write_run(root, self.suite_manifest(["consult"]), rows)
                result = self.run_cli("summarize-prompt-eval.py", [root / "results.jsonl"])
                self.assertNotEqual(result.returncode, 0)
                stderr = result.stderr.decode("utf-8", "replace")
                self.assertIn("results.jsonl:1:", stderr)
                self.assertIn("receipt row checks must be an object of booleans", stderr)



class IdentityTypingAndStatsHygieneTests(unittest.TestCase):
    """N5 follow-ups: named rejections for wrong-typed identity fields and
    manifest repetitions, dependency_not_run stats hygiene, surrogate-safe
    stderr; plus the proxy harness pins."""

    RUN_ID = "0123456789abcdef"

    @staticmethod
    def _cli_env():
        # ASCII strict stderr reproduces the locale that made lone
        # surrogates crash mid-report (default stderr already uses
        # backslashreplace, so the pin needs the override).
        return dict(os.environ, LC_ALL="C", LANG="C",
                    PYTHONCOERCECLOCALE="0", PYTHONUTF8="0",
                    PYTHONIOENCODING="ascii:strict")

    def _write_run(self, directory, rows, manifest=None):
        directory = Path(directory)
        (directory / "results.jsonl").write_text(
            "".join(json.dumps(row, ensure_ascii=True) + "\n" for row in rows),
            encoding="utf-8")
        (directory / "manifest.json").write_text(json.dumps(manifest or {
            "variant": "v", "scenarios": ["consult"], "model_ids": ["m1"],
            "repetitions": 1, "run_id": self.RUN_ID}), encoding="utf-8")
        return directory

    def _receipt_row(self, **overrides):
        row = json.loads(GOOD_RECEIPT_LINE)
        row.update(run_id=self.RUN_ID, model_id="m1", model="fixture", scenario="consult")
        row.update(overrides)
        return row

    def test_wrong_typed_identity_fields_are_named_at_read_time(self):
        # scenario 5 (int) beside "consult": the gap reconciliation crashes
        # with a bare pathless TypeError before this fix.
        for summarizer, script in ((legacy, "summarize-prompt-eval.py"),
                                   (stats, "summarize-prompt-community.py")):
            with self.subTest(summarizer=script), tempfile.TemporaryDirectory() as directory:
                # Two unplanned mixed-type keys are what made the gap
                # reconciliation sorted() crash with a bare TypeError
                # pre-fix (a single unplanned key sorts fine, and
                # validate_row_identity only runs after reconciliation).
                rows = [self._receipt_row(turn=0, scenario="consult", partition="regression"),
                        self._receipt_row(turn=0, scenario="consult", model_id="m"),
                        self._receipt_row(turn=0, scenario=5, model_id="m")]
                rows[1]["checks"] = {"completed": True}
                rows[1]["dimensions"] = {"outcome": {}, "workflow": {}, "safety": {}}
                rows[1]["passed"] = True
                rows[2]["checks"] = {"completed": True}
                rows[2]["dimensions"] = {"outcome": {}, "workflow": {}, "safety": {}}
                rows[2]["passed"] = True
                self._write_run(directory, rows)
                command = [sys.executable, str(SCRIPTS_STATS / script),
                           str(Path(directory) / "results.jsonl")]
                if script.endswith("community.py"):
                    command += ["--repetitions", "1"]
                result = subprocess.run(command, capture_output=True, text=True, timeout=60)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("TypeError", result.stdout + result.stderr,
                                 "wrong-typed identity must be named at read time")
                self.assertIn("receipt row scenario must be a string", result.stderr)

    def test_explicit_null_identity_fields_are_named_at_read_time(self):
        # Round-r2 P3 (1053-F4 FIXED-INCOMPLETE): the 17a041a5f typing mirror
        # copied validate_row_identity's run_id None exemption, so an
        # explicit null identity field (hand-edited/foreign receipts only —
        # writers never emit nulls) still crashed aggregation with a bare
        # pathless TypeError: sorted(groups.items()) in the eval summarizer
        # and sorted(set(PAIRED_VARIANTS) | {row["variant"] ...}) in the
        # community gap reconciliation.
        for script in ("summarize-prompt-eval.py", "summarize-prompt-community.py"):
            with self.subTest(summarizer=script), tempfile.TemporaryDirectory() as directory:
                rows = [self._receipt_row(turn=0, variant=None),
                        self._receipt_row(turn=0, variant=None, model_id="m2", model="m2")]
                self._write_run(directory, rows)
                command = [sys.executable, str(SCRIPTS_STATS / script),
                           str(Path(directory) / "results.jsonl")]
                if script.endswith("community.py"):
                    command += ["--repetitions", "1"]
                result = subprocess.run(command, capture_output=True, text=True, timeout=60)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("TypeError", result.stdout + result.stderr,
                                 "explicit null identity must be named at read time "
                                 "(RED pre-fix: bare sorted() TypeError)")
                self.assertIn("receipt row variant must be a string", result.stderr)

    def test_wrong_typed_run_id_is_named_at_read_time(self):
        # Round-r14 F2 typing pin: both summarizer readers have rejected a
        # wrong-typed run_id (int/bool) with a named error since the
        # run_id dedup-key hardening, but nothing pinned the check — a
        # deleted check would regress silently into the unhashable-key
        # handler or a bare aggregation crash. RED proof: deleting either
        # reader's run_id type check turns these legs RED (mutation probe
        # recorded in the fix report).
        for script in ("summarize-prompt-eval.py", "summarize-prompt-community.py"):
            for bad_run_id in (5, True):
                with self.subTest(summarizer=script, run_id=bad_run_id), \
                        tempfile.TemporaryDirectory() as directory:
                    rows = [self._receipt_row(turn=0, run_id=bad_run_id)]
                    self._write_run(directory, rows)
                    command = [sys.executable, str(SCRIPTS_STATS / script),
                               str(Path(directory) / "results.jsonl")]
                    if script.endswith("community.py"):
                        command += ["--repetitions", "1"]
                    result = subprocess.run(command, capture_output=True, text=True, timeout=60)
                    self.assertNotEqual(result.returncode, 0)
                    # The named (file:line) form is load-bearing: the
                    # downstream family_groups mirror raises the same
                    # message pathlessly, so a deleted reader check must
                    # still turn this leg RED (mutation-verified).
                    self.assertIn("results.jsonl:1: receipt row run_id must be a string or null",
                                  result.stderr,
                                  "a wrong-typed run_id must be named at read time")
                    self.assertNotIn("ValueError: receipt row run_id must be a string or null",
                                     result.stdout + result.stderr,
                                     "the bare pathless aggregation error must not surface")

    def test_run_id_typing_keeps_the_string_and_null_allowances(self):
        # Control legs for the run_id typing pin: the check must keep
        # admitting exactly the shapes the writers emit and the legacy
        # corpora carry — a non-null string and explicit null — so a
        # tightened check (e.g. rejecting null) cannot slip in unnoticed.
        for script, extra in (("summarize-prompt-eval.py", []),
                              ("summarize-prompt-community.py", ["--repetitions", "1"])):
            for run_id in (self.RUN_ID, None):
                with self.subTest(summarizer=script, run_id=run_id), \
                        tempfile.TemporaryDirectory() as directory:
                    rows = [self._receipt_row(turn=0, run_id=run_id, variant="baseline"),
                            self._receipt_row(turn=0, run_id=run_id, variant="candidate")]
                    (Path(directory) / "results.jsonl").write_text(
                        "".join(json.dumps(row, ensure_ascii=True) + "\n" for row in rows),
                        encoding="utf-8")
                    result = subprocess.run(
                        [sys.executable, str(SCRIPTS_STATS / script),
                         str(Path(directory) / "results.jsonl")] + extra,
                        capture_output=True, text=True, timeout=60)
                    self.assertEqual(result.returncode, 0, result.stderr[-400:])
                    self.assertNotIn("run_id must be a string or null", result.stderr)

    def test_negative_repetition_is_named_at_read_time(self):
        # Round-r9 P3 (B7 probe): repetition -1 passes the plain-int typing
        # but crashes family_groups with a bare pathless ValueError
        # ("incomplete task family"); the readers must name the file and
        # line like every other malformed-row shape (mirrors
        # manifest_repetitions' non-negative shape). RED pre-fix at the
        # reader: the surfaced error had no path.
        for script in ("summarize-prompt-eval.py", "summarize-prompt-community.py"):
            with self.subTest(summarizer=script), tempfile.TemporaryDirectory() as directory:
                rows = [self._receipt_row(turn=0, repetition=-1)]
                self._write_run(directory, rows)
                command = [sys.executable, str(SCRIPTS_STATS / script),
                           str(Path(directory) / "results.jsonl")]
                if script.endswith("community.py"):
                    command += ["--repetitions", "1"]
                result = subprocess.run(command, capture_output=True, text=True, timeout=60)
                self.assertNotEqual(result.returncode, 0)
                output = result.stdout + result.stderr
                self.assertNotIn("incomplete task family", output,
                                 "the bare pathless aggregation error must not surface")
                self.assertIn("receipt row repetition must be a non-negative integer",
                              result.stderr)

    def test_manifest_repetitions_above_the_sanity_cap_are_named(self):
        # Round-r2 P3 cardinality cap (1053-F4 P3-1): repetitions=1e9 hung
        # the plan-reconciliation loops and the expected-set build. Direct
        # unit pin (RED pre-fix: the value is returned unvalidated).
        with self.assertRaisesRegex(ValueError, r"sanity cap of 1000000"):
            stats.manifest_repetitions({"repetitions": 1_000_001}, shown_as="cap-pin")
        self.assertEqual(stats.manifest_repetitions({"repetitions": 1_000_000},
                                                    shown_as="cap-boundary"), 1_000_000,
                         "the cap admits the boundary value")

    def test_absurd_turn_value_is_named_instead_of_materialized(self):
        # Round-r2 P3 cardinality cap: turn=5e6 with an absent case.json
        # previously pulled +221 MiB into the weak partial check's
        # list(range(max(turn)+1)); the reader now names it before any
        # reconciliation. Eval CLI (RED pre-fix: exit 0).
        with tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=1_000_001)]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-eval.py"),
                 str(Path(directory) / "results.jsonl")],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("exceeds the sanity cap", result.stderr)
            self.assertIn("receipt row turn", result.stderr)
        # Community reader carries the same named cap.
        with tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=1_000_001, variant="baseline"),
                    self._receipt_row(turn=1_000_001, variant="candidate")]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-community.py"),
                 str(Path(directory) / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, text=True, timeout=60)
            self.assertIn("exceeds the sanity cap", result.stderr)

    def test_turn_cap_admits_the_boundary_turn_for_both_summarizers(self):
        # ±1 leg (round-r9 P3, B12 pin-strength note): turn ==
        # MAX_RECEIPT_TURN (1_000_000) must stay admitted, mirroring the
        # repetitions cap's both-legs pinning; a `>` → `>=` mutation in
        # either reader's turn check would otherwise pass the whole suite.
        # GREEN-at-base regression guard — the RED proof is the mutation
        # probe recorded in the fix report.
        with self.subTest(summarizer="summarize-prompt-eval.py"), \
                tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=1_000_000)]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-eval.py"),
                 str(Path(directory) / "results.jsonl")],
                capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr[-400:])
            self.assertNotIn("exceeds the sanity cap", result.stderr)
            self.assertEqual(json.loads(result.stdout)[0]["scenarios"]["consult"]["turns"], 1,
                             "the boundary turn stays admitted and counted")
        # Community reader carries the same admit leg. The boundary turn
        # passes the reader; the (pre-existing) complete-family check is
        # what then refuses a lone huge-turn receipt (the community
        # aggregation requires turns 0..floor-1), so the refusal that must
        # surface is the family one, never the cap.
        with self.subTest(summarizer="summarize-prompt-community.py"), \
                tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=1_000_000, variant="baseline"),
                    self._receipt_row(turn=1_000_000, variant="candidate")]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-community.py"),
                 str(Path(directory) / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("exceeds the sanity cap", result.stderr,
                             "the reader cap must admit turn == MAX_RECEIPT_TURN")
            self.assertIn("incomplete task family", result.stderr,
                          "the boundary turn must be refused downstream by the "
                          "pre-existing complete-family check, not by the cap")

    def test_absurd_repetition_value_is_named_instead_of_materialized(self):
        # Round-r14 F2 repetition sanity cap (mirrors the turn cap above):
        # a hand-edited manifest-less row with a huge repetition passes the
        # plain-int and non-negative reader checks, then dies inside
        # family_groups with the bare pathless "incomplete task family"
        # ValueError once a declared count is available (probed pre-fix:
        # repetition=10**400 with --repetitions 1), or is silently
        # aggregated when none is (probed pre-fix: the legacy CLI exited 0).
        # Both readers must name the file and line at the cap instead.
        with self.subTest(summarizer="summarize-prompt-eval.py"), \
                tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(repetition=10 ** 400)]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-eval.py"),
                 str(Path(directory) / "results.jsonl")],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0,
                                "RED pre-fix: the over-cap row was silently aggregated (exit 0)")
            self.assertIn("receipt row repetition", result.stderr)
            self.assertIn("exceeds the sanity cap", result.stderr)
            self.assertNotIn("incomplete task family", result.stdout + result.stderr,
                             "the bare pathless aggregation error must not surface")
        # Community reader carries the same named cap.
        with self.subTest(summarizer="summarize-prompt-community.py"), \
                tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(repetition=10 ** 400, variant="baseline"),
                    self._receipt_row(repetition=10 ** 400, variant="candidate")]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-community.py"),
                 str(Path(directory) / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0,
                                "RED pre-fix: bare pathless ValueError('incomplete task family')")
            self.assertIn("receipt row repetition", result.stderr)
            self.assertIn("exceeds the sanity cap", result.stderr)
            self.assertNotIn("incomplete task family", result.stderr,
                             "the bare pathless aggregation error must not surface")

    def test_repetition_cap_admits_the_boundary_repetition_for_both_summarizers(self):
        # ±1 leg mirroring the turn-cap boundary pin: repetition ==
        # MAX_RECEIPT_REPETITION (1_000_000) must stay admitted by both
        # readers; a `>` → `>=` mutation in either reader's repetition
        # check would otherwise pass the whole suite. GREEN-at-base
        # regression guard — the RED proof is the mutation probe recorded
        # in the fix report.
        with self.subTest(summarizer="summarize-prompt-eval.py"), \
                tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(repetition=1_000_000)]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-eval.py"),
                 str(Path(directory) / "results.jsonl")],
                capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr[-400:])
            self.assertNotIn("exceeds the sanity cap", result.stderr)
            self.assertEqual(json.loads(result.stdout)[0]["scenarios"]["consult"]["turns"], 1,
                             "the boundary repetition stays admitted and counted")
        # Community reader carries the same admit leg. The boundary
        # repetition passes the reader; the (pre-existing) declared-count
        # family check is what then refuses it (repetition >= --repetitions
        # 1), so the refusal that must surface is the family one, never
        # the cap.
        with self.subTest(summarizer="summarize-prompt-community.py"), \
                tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(repetition=1_000_000, variant="baseline"),
                    self._receipt_row(repetition=1_000_000, variant="candidate")]
            (Path(directory) / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-community.py"),
                 str(Path(directory) / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("exceeds the sanity cap", result.stderr,
                             "the reader cap must admit repetition == MAX_RECEIPT_REPETITION")
            self.assertIn("incomplete task family", result.stderr,
                          "the boundary repetition must be refused downstream by the "
                          "pre-existing declared-count family check, not by the cap")

    def test_partial_turn_gaps_compare_cardinality_without_materializing(self):
        # The partial classifier must keep detecting gapped families
        # ({0, 2} against a declared 3-turn plan) via the cardinality
        # comparison, and a huge present turn must classify without
        # materializing list(range(n)) (probed pre-fix: +221 MiB at 5e6).
        # The without-materializing claim is asserted, not just documented
        # (round-r9 P3, B12 pin-strength note): a recording builtins.range
        # wrapper must never observe the weak check's max(turn)+1 bound
        # (the exact reinstated-materialization signature); the only
        # Python-level range call in input_plan_gaps' transitive closure
        # is the expected set's range(repetitions), which the recorder
        # delegates untouched.

        def rows_for_key(turns, key):
            variant, model, repetition, scenario = key
            return [self._receipt_row(turn=turn, variant=variant, model_id=model,
                                      repetition=repetition, scenario=scenario)
                    for turn in turns]

        key = ("candidate", "m1", 0, "consult")
        real_range = builtins.range
        range_calls = []

        def recording_range(*args):
            range_calls.append(args)
            return real_range(*args)

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            (Path(directory) / "manifest.json").write_text(json.dumps({
                "variant": "candidate", "scenarios": ["consult"],
                "model_ids": ["m1"], "repetitions": 1, "run_id": self.RUN_ID}),
                encoding="utf-8")
            gapped_rows = rows_for_key([0, 2], key)
            with mock.patch.object(builtins, "range", side_effect=recording_range):
                gaps = stats.input_plan_gaps(path, gapped_rows, turn_counts={key: 3})
            self.assertIn(key, [tuple(entry) for entry in gaps["partial"]],
                         "a gapped family must stay partial under the cardinality compare")
            huge_rows = rows_for_key([0, 5_000_000], key)
            with mock.patch.object(builtins, "range", side_effect=recording_range):
                gaps = stats.input_plan_gaps(path, huge_rows)
            self.assertIn(key, [tuple(entry) for entry in gaps["partial"]],
                         "the non-contiguous huge turn must classify without "
                         "materializing the expected sequence")
        # Recorder-liveness control: the expected-set build's range call
        # proves the wrapper actually sat on builtins.range for both calls
        # (a silently dead recorder would make the guard below vacuous).
        self.assertTrue(range_calls,
                        "the range recorder must observe input_plan_gaps' "
                        "expected-set build")
        self.assertFalse(
            any(args and args[0] == 5_000_001 for args in range_calls),
            "the weak partial check must compare cardinality without calling "
            "range(max(turn)+1) (the reinstated list(range(...)) would "
            "allocate +221 MiB at turn=5e6)")

    def test_tool_failure_kinds_non_integer_counts_are_named(self):
        with tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=0, tool_failure_kinds={"tool_error": "s"})]
            self._write_run(directory, rows)
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-community.py"),
                 str(Path(directory) / "results.jsonl"), "--repetitions", "1"],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("TypeError", result.stdout + result.stderr)
            self.assertIn("tool_failure_kinds must map string kinds to non-negative integers",
                          result.stderr)

    def test_string_manifest_repetitions_is_named(self):
        with tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=0)]
            self._write_run(directory, rows, manifest={
                "variant": "v", "scenarios": ["consult"], "model_ids": ["m1"],
                "repetitions": "3", "run_id": self.RUN_ID})
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-eval.py"),
                 str(Path(directory) / "results.jsonl")],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("TypeError", result.stdout + result.stderr)
            self.assertIn("run manifest repetitions must be a non-negative integer",
                          result.stderr)

    def test_percentile_is_folded_into_family_stats_with_caller_rounding(self):
        # Round-10 review: percentile existed as a byte-twin duplicated
        # across both summarizers (4 vs 3 digits). The single implementation
        # lives in the community stats module with a digits parameter; the
        # legacy summarizer keeps its 3-digit rounding.
        self.assertEqual(stats.percentile([1.23456], 0.5), 1.2346,
                         "the community default stays 4 digits")
        self.assertEqual(stats.percentile([1.23456], 0.5, digits=3), 1.235)
        self.assertEqual(legacy.percentile([1.23456], 0.5), 1.235,
                         "the legacy delegate keeps its 3-digit rounding")
        # End-to-end: the suite p90 output still rounds to 3 digits.
        rows = [dict(variant="candidate", model="display", model_id="profile-a",
                     repetition=repetition, scenario="consult", turn=0, passed=True,
                     partition="regression", grader_revision="r" * 64,
                     dimensions={"outcome": {"correct": True}, "workflow": {}, "safety": {}},
                     checks={"completed": True}, model_requests=[], elapsed_secs=elapsed,
                     tool_calls=0, failed_tools=0, unsettled_tools=0, usage=None,
                     run_id="0123456789abcdef")
                for repetition, elapsed in ((0, 0.3333), (1, 0.6666))]
        summary = legacy.summarize(rows)
        self.assertEqual(summary["turn_p90_secs"], 0.633)

    def test_json_reject_helpers_are_folded_to_the_community_copies(self):
        # Round-10 review: _reject_json_constant/_reject_nonfinite_float
        # were hand-duplicated; the suite reader now routes through the
        # already-shared family_stats module (the audit/adjudication/
        # calibration copies belong to other lanes and stay untouched).
        self.assertFalse(hasattr(legacy, "_reject_json_constant"))
        self.assertFalse(hasattr(legacy, "_reject_nonfinite_float"))
        # The folded implementations keep their named rejections.
        with self.assertRaisesRegex(ValueError, "non-finite JSON constant NaN"):
            json.loads("NaN", parse_constant=stats._reject_json_constant)
        with self.assertRaisesRegex(ValueError, "non-finite JSON number 1e400"):
            json.loads("1e400", parse_float=stats._reject_nonfinite_float)

    def test_safe_sum_docstring_no_longer_claims_dead_int_row_overflow(self):
        # Ints above 2**53 are already rejected upstream by finite_number
        # (MAX_SAFE_METRIC_INT), so "two 10**308 int rows stay ints" was a
        # dead claim; only the float-sum overflow path is live.
        docstring = stats.safe_sum.__doc__ or ""
        self.assertNotIn("stay ints", docstring)
        self.assertIn("MAX_SAFE_METRIC_INT", docstring)
        # Behavior control: the float-sum overflow path still omits the field
        # (ints above 2**53 are rejected upstream; floats overflow the sum).
        self.assertIsNone(stats.safe_sum([10 ** 308, 10 ** 308]),
                          "int rows beyond 2**53 are rejected upstream, not summed")
        self.assertIsNone(stats.safe_sum([1e308, 1e308]),
                          "the live float-sum overflow path is still fail-closed")

    def test_dependency_rows_are_excluded_from_elapsed_stats(self):
        ran = self._receipt_row(turn=0, elapsed_secs=12.3, status="completed")
        skipped = self._receipt_row(turn=1, elapsed_secs=0, status="dependency_not_run",
                                    passed=False,
                                    checks={"completed": False,
                                            "dependency_session_available": False})
        summary = legacy.summarize([ran, skipped], require_complete_families=False)
        self.assertEqual(summary["turn_median_secs"], 12.3,
                         "a never-run row must not pull the turn median down")
        self.assertEqual(summary["elapsed_total_secs"], 12.3)
        self.assertEqual(summary["turn_p90_secs"], 12.3)
        scenario_block = summary["scenarios"]["consult"]
        self.assertEqual(scenario_block["median_secs"], 12.3)
        self.assertNotIn("dependency_session_available", scenario_block["failed_checks"],
                         "a harness-side dependency fact is not a model-check failure")
        self.assertIn("dependency_session_available", scenario_block["harness_failures"])
        self.assertEqual(scenario_block["turns"], 2,
                         "the completeness surface keeps counting skipped turns")

    def test_lone_surrogate_in_gaps_writes_stderr_without_crash(self):
        with tempfile.TemporaryDirectory() as directory:
            rows = [self._receipt_row(turn=0, run_id="bad\ud800")]
            self._write_run(directory, rows, manifest={
                "variant": "v", "scenarios": ["consult"], "model_ids": ["m1"],
                "repetitions": 1, "run_id": "ok-run"})
            result = subprocess.run(
                [sys.executable, str(SCRIPTS_STATS / "summarize-prompt-eval.py"),
                 str(Path(directory) / "results.jsonl")],
                capture_output=True, text=True, timeout=60, env=self._cli_env())
            self.assertEqual(result.returncode, 0,
                             f"surrogate gaps must not crash the report: {result.stderr[-400:]}")
            self.assertNotIn("UnicodeEncodeError", result.stderr)
            self.assertIn("bad\\ud800", result.stderr)
            self.assertNotIn("bad\ud800", result.stderr)



class GradeContainedReceiptContractTests(PlanFixturesMixin, unittest.TestCase):
    """Round-2 P2-2 (1053-F4 F1): the community writer's containment-degraded
    receipt must satisfy the disclosed downstream contract — "completed is
    the one check every runner shape records" — so one torn wrapper snapshot
    degrades only its own row instead of blocking the whole run's statistics,
    adjudication and calibration."""

    @staticmethod
    def grade_contained_row(variant, checks):
        row = PlanFixturesMixin.community_row(
            variant=variant, scenario="consult", repetition=0, turn=0,
            passed=False, status="completed",
            dimensions={"outcome": {"grade_contained": False},
                        "workflow": {}, "safety": {}},
            checks=checks)
        return row

    def test_grade_contained_row_passes_summarizers_and_validator(self):
        new_shape = {"grade_contained": False, "completed": False,
                     "turn_trace_available": False}
        rows = [self.grade_contained_row("baseline", new_shape),
                self.grade_contained_row("candidate", new_shape)]
        # Shared validator (adjudication + calibration inherit it verbatim).
        for row in rows:
            adjudication.validate_receipt_payload(row, "receipt")
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            receipt.write_text("".join(json.dumps(row) + "\n" for row in rows),
                               encoding="utf-8")
            result = self.run_cli("summarize-prompt-community.py", [receipt],
                                  "--repetitions", "1")
            self.assertEqual(result.returncode, 0,
                             "the writer's own containment receipt must summarize: "
                             + result.stderr.decode("utf-8", "replace")[-400:])
            report = json.loads(result.stdout.decode("utf-8"))
            group = report["groups"][0]
            self.assertEqual(group["passed_turns"], 0)
            self.assertEqual(group["per_case"]["consult"], {"passed": 0, "attempts": 1})
            # The generic summarizer keeps the row classified: both contained
            # checks stay visible in the scenario's failed_checks section.
            generic = self.run_cli("summarize-prompt-eval.py", [receipt])
            self.assertEqual(generic.returncode, 0,
                             generic.stderr.decode("utf-8", "replace")[-400:])
            scenarios = json.loads(generic.stdout.decode("utf-8"))[0]["scenarios"]
            failed_checks = scenarios["consult"]["failed_checks"]
            self.assertIn("grade_contained", failed_checks)
            self.assertIn("completed", failed_checks)

    def test_pre_fix_writer_shape_is_still_rejected_by_the_community_reader(self):
        # RED-proof of the P2-2 bug: the OLD writer shape (no completed key)
        # is refused by summarize-prompt-community with the named essential-
        # check error — that refusal against the writer's own receipt is the
        # bug; the fix moved the writer, not the reader.
        old_shape = {"grade_contained": False, "turn_trace_available": False}
        rows = [self.grade_contained_row("baseline", old_shape),
                self.grade_contained_row("candidate", old_shape)]
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            receipt.write_text("".join(json.dumps(row) + "\n" for row in rows),
                               encoding="utf-8")
            result = self.run_cli("summarize-prompt-community.py", [receipt],
                                  "--repetitions", "1")
            self.assertNotEqual(result.returncode, 0,
                                "the old shape (no completed) is the bug and must "
                                "stay rejected by the essential-completed guard")
            self.assertIn(b"essential completed check", result.stderr)


if __name__ == "__main__":
    unittest.main()
