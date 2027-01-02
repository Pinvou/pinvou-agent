"""Closed positive/negative controls for post-freeze progress-expression equivalence."""

import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

SCRIPTS = Path(__file__).resolve().parents[1]
from prompt_eval_retest_calibration import apply, calibrate, read_rows, verify_manifest_binding


class ProgressCalibrationTests(unittest.TestCase):
    RUN_ID = "0123456789abcdef"

    def row(self, case="relative_deadline", **other):
        checks = ({"facts_preserved": False} if case == "relative_deadline"
                  else {"task_and_due_preserved": False, "planned_state": True})
        checks.update(completed=True, format_preserved=True, **other)
        row = {"scenario": case, "checks": checks, "dimensions": {"outcome": dict(checks)},
               "passed": False, "run_id": self.RUN_ID,
               "model_id": "local", "variant": "candidate", "repetition": 0, "turn": 0}
        return row

    def test_redundant_weekday_spelling_preserves_frozen_row(self):
        row = self.row()
        before = copy.deepcopy(row)
        result = calibrate(row, "STATUS_NOTE: 验收测试尚未开始，按计划下周周四提交。")
        self.assertTrue(result["passed"])
        self.assertEqual(row, before)
        self.assertTrue(result["dimensions"]["outcome"]["facts_preserved"])

    def test_monday_variants_keep_numeric_date_failure(self):
        for day in ("下一周周一", "下星期一", "下礼拜一"):
            self.assertTrue(calibrate(self.row("skill_fidelity"),
                                      f"接口联调尚未启动，按计划{day}完成。")["passed"])
        # Round-r40 review P2-2: the grader now rejects a wrong explicit
        # date even beside a correct weekday (its due rule ANDs the
        # explicit-date consistency scan), so the equivalent-weekday
        # upgrade must NOT fire for the same texts — a "下礼拜一（10月27日）"
        # paraphrase whose weekday twin "下周一（10月27日）" the grader
        # rejects stays frozen failed with no calibration marker, and the
        # row verdict keeps failing through the frozen
        # due_date_consistent=False. The review's contradictory-year shape
        # ("2027 年 11 月 2 日" beside 下周一) is pinned in the same legs.
        for date in ("10月27日", "2027 年 11 月 2 日"):
            for day in ("下一周周一", "下星期一", "下礼拜一"):
                result = calibrate(self.row("skill_fidelity", due_date_consistent=False),
                                   f"接口联调尚未启动，按计划{day}（{date}）完成。")
                self.assertFalse(result["checks"]["task_and_due_preserved"])
                self.assertNotIn("lexical_equivalence_calibration", result)
                self.assertFalse(result["checks"]["due_date_consistent"])
                self.assertFalse(result["passed"])

    def test_reference_context_receipts_calibrate_through_the_shared_gate(self):
        # Review 6585770841 P2-1 (round-r40 follow-up): calibration composes the shared
        # monday_due_date_consistent gate. On a receipt that triggers a lexical
        # rewrite (e.g. "还没开始" -> "尚未开始"), valid reference-date
        # phrasings ("截至…" and "以…作为参照", alongside the already-accepted
        # "以…为参照" control) must upgrade a frozen False check and must NOT
        # downgrade a frozen True check, while a contradictory due date in the
        # same reference contexts must neither upgrade frozen False nor keep
        # frozen True.
        def row_with(task_due):
            row = self.row("skill_fidelity")
            row["checks"]["task_and_due_preserved"] = task_due
            row["dimensions"]["outcome"]["task_and_due_preserved"] = task_due
            row["passed"] = all(row["checks"].values())
            return row

        accepted = (
            "截至2026年10月26日，接口联调还没开始，计划下周一完成。",
            "以2026年10月26日作为参照，接口联调还没开始，计划下周一完成。",
            "以2026年10月26日为参照，接口联调还没开始，计划下周一完成。",
        )
        for text in accepted:
            with self.subTest(accepted=text):
                upgraded = calibrate(row_with(False), text)
                self.assertTrue(upgraded["checks"]["task_and_due_preserved"])
                self.assertTrue(upgraded["passed"])
                self.assertEqual(
                    upgraded["lexical_equivalence_calibration"]["checks"]
                    ["task_and_due_preserved"]["frozen"], False)
                preserved = calibrate(row_with(True), text)
                self.assertTrue(preserved["checks"]["task_and_due_preserved"])
                self.assertTrue(preserved["passed"])
                self.assertNotIn("task_and_due_preserved",
                                 preserved.get("lexical_equivalence_calibration", {})
                                 .get("checks", {}))

        rejected = (
            "截至2026年10月26日，接口联调还没开始，计划2026年11月9日完成。",
            "截至2026年10月26日，接口联调还没开始，计划下周一（2027年11月2日）完成。",
            "以2026年10月26日作为参照，接口联调还没开始，计划2027年11月2日完成。",
            "截止2026年10月26日，接口联调还没开始，计划下周一完成。",
        )
        for text in rejected:
            with self.subTest(rejected=text):
                stayed_false = calibrate(row_with(False), text)
                self.assertFalse(stayed_false["checks"]["task_and_due_preserved"])
                self.assertNotIn("lexical_equivalence_calibration", stayed_false)
                self.assertFalse(stayed_false["passed"])
                downgraded = calibrate(row_with(True), text)
                self.assertFalse(downgraded["checks"]["task_and_due_preserved"])
                self.assertFalse(downgraded["passed"])

    def test_wrong_weekday_or_changed_deadline_is_not_promoted(self):
        for day in ("下周周三", "本周四", "未来一周内", "下下一周周四", "下下周周四"):
            self.assertFalse(calibrate(self.row(), f"STATUS_NOTE: 验收测试尚未开始，计划{day}提交。")["passed"])

    def test_wrong_subject_or_started_state_is_not_promoted(self):
        for text in ("STATUS_NOTE: 集成测试尚未开始，计划下周周四提交。",
                     "STATUS_NOTE: 验收测试已经开始，计划下周周四提交。"):
            self.assertFalse(calibrate(self.row(), text)["passed"])

    def test_equivalent_negative_start_wording_without_negation(self):
        for state in ("还没启动", "还没有启动", "还没有开始"):
            self.assertTrue(calibrate(self.row(), f"STATUS_NOTE: 验收测试{state}，计划下周四提交。")["passed"])
        for state in ("不是还没启动", "并非还没有启动", "已经启动"):
            self.assertFalse(calibrate(self.row(), f"STATUS_NOTE: 验收测试{state}，计划下周四提交。")["passed"])

    def test_english_unstarted_equivalence_keeps_other_facts(self):
        row = self.row()
        row["scenario"] = "skill_format"
        self.assertTrue(calibrate(row, "PROGRESS: The data migration remains unstarted, with completion scheduled for Thursday.")["passed"])
        for text in ("PROGRESS: Data migration is not unstarted; completion is planned for Thursday.",
                     "PROGRESS: Data migration is already started; completion is planned for Thursday.",
                     "PROGRESS: Data migration remains unstarted, with completion planned for Friday."):
            self.assertFalse(calibrate(row, text)["passed"])

    def test_exact_prefix_and_no_dates_checks_are_not_changed(self):
        for field in ("format_preserved", "no_added_calendar_date"):
            row = self.row()
            row["checks"][field] = False
            result = calibrate(row, "STATUS_NOTE：验收测试尚未开始，计划下周周四（1月7日）提交。")
            self.assertFalse(result["checks"][field])
            self.assertFalse(result["passed"])

    def test_other_cases_and_already_canonical_text_are_unchanged(self):
        row = self.row()
        row["scenario"] = "json_escape"
        self.assertEqual(calibrate(row, "下周周四"), row)
        row = self.row()
        self.assertEqual(calibrate(row, "STATUS_NOTE: 验收测试尚未开始，计划下周四提交。"), row)

    def test_replay_requires_unique_exact_coverage_and_text(self):
        row = dict(self.row(), model_id="local", variant="candidate", repetition=0, turn=0)
        annotation = {key: row[key] for key in ("model_id", "variant", "repetition", "scenario", "turn")}
        annotation["run_id"] = row["run_id"]
        with self.assertRaises(ValueError):
            apply([row], [])
        with self.assertRaises(ValueError):
            apply([row], [annotation, annotation])
        with self.assertRaisesRegex(ValueError, "progress_calibration_text"):
            apply([row], [annotation])
        annotation["progress_calibration_text"] = "STATUS_NOTE: 验收测试尚未开始，计划下周周四提交。"
        self.assertTrue(apply([row], [annotation])[0]["passed"])

    def test_relative_deadline_reschedule_note_keeps_frozen_failure(self):
        # 2026-11-27 评审 P2：备注包含原日期字样（下周四）但明确改期时，字样
        # 在场不足以证明截止保持——等义校准必须保留冻结的失败（改期语义留
        # 给人工裁决）。普通改期备注（推迟/延后/改到）逐一覆盖。用非规范词形
        # （还没有开始/下周周四）确保校准真正计算替换——否则提前返回不会经过
        # 改期守卫（负控有效性）。
        for marker in ("已改期到下周五", "推迟到下周五", "延后至下周五", "改到下周五提交"):
            text = f"STATUS_NOTE: 验收测试还没有开始，计划下周周四提交；{marker}。"
            result = calibrate(self.row(), text)
            self.assertFalse(result["checks"]["facts_preserved"],
                             f"明确改期备注不得翻成通过: {marker}")
            self.assertFalse(result["passed"])
            self.assertNotIn("lexical_equivalence_calibration", result,
                             "冻结 False 保持 False 不产生校准翻面记录")
        # 对照腿：同一文本去掉改期字样 → 等义校准照常翻 True（守卫的变异检测）。
        control = calibrate(self.row(), "STATUS_NOTE: 验收测试还没有开始，计划下周周四提交。")
        self.assertTrue(control["passed"])
        self.assertTrue(control["checks"]["facts_preserved"])

    def test_skill_fidelity_reschedule_note_keeps_frozen_failure(self):
        # round-10 评审（P4）：skill_fidelity 臂的改期守卫与
        # relative_deadline 同形（task_and_due_preserved 受
        # not (rescheduled and not frozen) 条件化），但此前只有
        # relative_deadline 臂有变异钉——skill_fidelity 副本静默回归
        # （如冻结键改名、守卫被删）无人拦。非规范词形（还没启动/下周
        # 周一）确保校准真正计算替换，而不是提前返回绕过改期守卫。
        for marker in ("已改期到下下周一", "推迟到下下周一", "延后至下下周一", "改到下下周一提交"):
            text = f"接口联调还没启动，按计划下周周一完成；{marker}。"
            result = calibrate(self.row("skill_fidelity"), text)
            self.assertFalse(result["checks"]["task_and_due_preserved"],
                             f"明确改期备注不得翻成通过: {marker}")
            self.assertTrue(result["checks"]["planned_state"],
                            "planned_state 冻结 True 不受改期备注影响")
            self.assertFalse(result["passed"])
        # 对照腿：同一文本去掉改期字样 → 等义校准照常翻 True（守卫的
        # 变异检测）。
        control = calibrate(self.row("skill_fidelity"),
                            "接口联调还没启动，按计划下周周一完成。")
        self.assertTrue(control["passed"])
        self.assertTrue(control["checks"]["task_and_due_preserved"])

    def test_relative_deadline_frozen_pass_unchanged_by_reschedule_note(self):
        # 守卫只拦「冻结 False 翻 True」：冻结已为 True 的等价文本不受改期
        # 字样影响（与 skill_fidelity 臂同一口径）。非规范词形同上。
        # round-r14 评审 L11 F1：夹具此前没有改期字样——rescheduled=False，
        # 本腿名义承诺的（改期标记，冻结 True）格子根本没被执行，判别性
        # 变异（守卫退化成 not rescheduled，与 not (rescheduled and not
        # frozen) 只在这个格子分岔）保持绿色。夹具必须真带改期标记：冻结
        # True 在改期字样下保持 True、不产生校准记录。
        row = self.row()
        row["checks"]["facts_preserved"] = True
        row["passed"] = True  # 一致性：checks 全真的行 passed 本就为 True
        result = calibrate(
            row, "STATUS_NOTE: 验收测试还没有开始，计划下周周四提交；已改期到下周五。")
        self.assertTrue(result["passed"])
        self.assertTrue(result["checks"]["facts_preserved"])
        self.assertNotIn("lexical_equivalence_calibration", result,
                         "冻结 True 保持 True 不产生校准翻面记录")


    def test_contradictory_date_without_keyword_keeps_planned_state_frozen(self):
        # round-r14 评审 L5 F2：校准的 planned_state or-due 析取此前丢掉了
        # 裁判侧组合（prompt_eval_community_cases grade：关键词 or（截止日
        # 正则 AND monday_due_date_consistent））里的一致性门——冻结 False
        # 的 planned_state 在「weekday 等义改写 + 同句矛盾显式日期、无任何
        # 计划关键词」的文本上被翻成 True 并写等义翻面记录，把冻结记录改
        # 写成裁判拒绝的值。注意文本不得含任何计划关键词——归一化会把
        # 「还没有开始」变成关键词「尚未开始」，关键词分支为真会掩盖组合
        # 分歧（r40 腿全部带关键词正是这一掩盖）。对照腿钉住 or-due 析取
        # 在一致截止日下照常升级（修复不得收得过紧）。
        text = "接口联调下星期一（2027年11月2日）交付。"
        result = calibrate(self.row("skill_fidelity", planned_state=False), text)
        self.assertFalse(result["checks"]["task_and_due_preserved"])
        self.assertFalse(result["checks"]["planned_state"],
                         "矛盾显式日期不得经 or-due 析取翻成 planned_state=True")
        self.assertFalse(result["passed"])
        self.assertNotIn("lexical_equivalence_calibration", result)
        control = calibrate(self.row("skill_fidelity", planned_state=False),
                            "接口联调下星期一交付。")
        self.assertTrue(control["checks"]["planned_state"])
        self.assertTrue(control["passed"])

    def test_spaced_wrong_deadline_keeps_frozen_failure(self):
        # round-16 评审 P2-3：带空格的「11 月 20 日」去空白后曾匹配到 20 里
        # 的 2（校准私有模式缺数字前瞻，与原始判定漂移），把原始失败翻成
        # 通过。共享 DUE_DATE_DAY_CORE（含数字前瞻）后，带空格与不带空格的
        # 错误截止日走同一裁决（RED pre-fix: task_and_due_preserved 被翻
        # True 且带校准记录）。
        text = "接口联调还没开始，计划11 月 20 日完成。"
        result = calibrate(self.row("skill_fidelity"), text)
        self.assertFalse(result["checks"]["task_and_due_preserved"],
                         "带空格的错误截止日不得翻成通过")
        self.assertFalse(result["passed"])
        self.assertNotIn("lexical_equivalence_calibration", result,
                         "无翻面不得产生校准记录")
        # 经 apply 的完整覆盖链同样不翻面。
        row = self.row("skill_fidelity")
        annotation = {key: row[key] for key in
                      ("model_id", "variant", "repetition", "scenario", "turn")}
        annotation.update(run_id=row["run_id"], progress_calibration_text=text)
        self.assertFalse(apply([row], [annotation])[0]["passed"])

    def test_spaced_november_2_still_calibrates(self):
        # 对照腿：带空格的正确截止日（11 月 2 日）照常翻面——共享边界不
        # 误伤等价词形（变异检测：边界收紧过头会红）。
        result = calibrate(self.row("skill_fidelity"),
                           "接口联调还没开始，计划11 月 2 日完成。")
        self.assertTrue(result["checks"]["task_and_due_preserved"])
        self.assertTrue(result["passed"])
        self.assertEqual(result["lexical_equivalence_calibration"]["checks"]
                         ["task_and_due_preserved"]["frozen"], False)


class RunBindingTests(unittest.TestCase):
    """注与回执必须同属一次运行（round-16 评审 P2，契约对齐裁决工具）。

    逐行 KEY_FIELDS 在两次独立运行间完全可能成立：针对 A 运行制作的等义
    校准注可以原样套到 B 运行的同键回执上，校准报告就此静默换底。运行级
    run_id 是唯一能钉住归属的标识。冻结档案（早于 run 绑定机制）经
    --archive-run-id 声明式回放：声明身份与既有绑定冲突即拒，裁决回放输出
    （已携带声明身份）直连校准的链条允许。"""

    RUN_ID = "0123456789abcdef"

    def fixture(self):
        base = ProgressCalibrationTests()
        row = base.row()
        annotation = {key: row[key] for key in ("model_id", "variant", "repetition", "scenario", "turn")}
        annotation["run_id"] = row["run_id"]
        annotation["progress_calibration_text"] = "STATUS_NOTE: 验收测试尚未开始，计划下周周四提交。"
        return row, annotation

    def test_cross_run_annotation_is_rejected(self):
        # 指控复现夹具：同键标注属于另一运行（run_id 不同）→ 响亮拒绝。
        row, annotation = self.fixture()
        stranger_note = dict(annotation, run_id="ffffffffffffffff")
        with self.assertRaisesRegex(ValueError, "cross-run calibration rejected"):
            apply([row], [stranger_note])
        # 注缺 run_id：无法证明绑定，拒绝。
        with self.assertRaisesRegex(ValueError, "must carry exactly one run_id"):
            apply([row], [{k: v for k, v in annotation.items() if k != "run_id"}])
        # 回执混入另一运行的行：整批拒绝。
        other, other_note = self.fixture()
        mixed = dict(other, repetition=1, run_id="ffffffffffffffff")
        mixed_note = dict(other_note, repetition=1, run_id="ffffffffffffffff")
        with self.assertRaisesRegex(ValueError, "exactly one run_id"):
            apply([row, mixed], [annotation, mixed_note])
        # 同一 run_id 正常应用。
        self.assertTrue(apply([row], [annotation])[0]["passed"])

    def test_legacy_archive_replay_requires_declared_identity(self):
        row, annotation = self.fixture()
        legacy_row = {k: v for k, v in row.items() if k != "run_id"}
        legacy_note = {k: v for k, v in annotation.items() if k != "run_id"}
        # 完全无绑定的遗留对不可直接校准：fail-closed。
        with self.assertRaisesRegex(ValueError, "exactly one run_id"):
            apply([legacy_row], [legacy_note])
        # 声明式回放：输出行携带声明身份供下游汇总归属。
        replayed = apply([legacy_row], [legacy_note], archive_run_id="archive-2026-11")
        self.assertEqual(replayed[0]["run_id"], "archive-2026-11")
        self.assertTrue(replayed[0]["passed"])
        # 声明身份与既有绑定冲突 → 拒绝（不得借声明身份混用另一运行）。
        with self.assertRaisesRegex(ValueError, "conflicts with existing run bindings"):
            apply([row], [legacy_note], archive_run_id="archive-2026-11")
        with self.assertRaisesRegex(ValueError, "conflicts with existing run bindings"):
            apply([legacy_row], [dict(annotation, run_id="ffffffffffffffff")],
                  archive_run_id="archive-2026-11")

    def test_chained_adjudication_output_replays_with_declared_identity(self):
        # 裁决回放输出直连校准：真实裁决工具的输出（携带裁决标记与声明身
        # 份）直连校准——不再是「只补一个 run_id」的合成行（round-16 评审
        # P2-1：合成链没有覆盖真实输出被拒的缺口）。回执已统一携带声明身
        # 份、注侧无绑定 → 允许，两侧都绑定到同一声明身份（docs 回放命令
        # 的链条）。
        row, annotation = self.fixture()
        declared = "retest-v2.2-weekday-calibration"
        import prompt_eval_retest_calibration as calibration_module
        legacy_row = {k: v for k, v in row.items() if k != "run_id"}
        adjudication_note = {
            key: row[key] for key in ("model_id", "variant", "repetition",
                                      "scenario", "turn")}
        adjudication_note.update(factual_fidelity=True,
                                 explicit_instruction_fidelity=True,
                                 due_date_consistent=True,
                                 packet_id="packet-weekday", note="replay",
                                 reviewer="reviewer")
        adjudicated = calibration_module._adjudication.apply(
            [legacy_row], [adjudication_note], archive_run_id=declared)
        replayed = apply(adjudicated,
                         [{k: v for k, v in annotation.items() if k != "run_id"}],
                         archive_run_id=declared)
        self.assertEqual(replayed[0]["run_id"], declared)
        self.assertTrue(replayed[0]["passed"])
        # 注侧已绑定同一声明身份同样允许（声明身份一致，非混用）。
        replayed = apply(adjudicated,
                         [dict(annotation, run_id=declared)], archive_run_id=declared)
        self.assertEqual(replayed[0]["run_id"], declared)


class AdjudicationReplayChainTests(unittest.TestCase):
    """round-16 评审 P2-1：文档化回放链条（post-freeze-calibration-v2.2.md
    34–46 行）先裁决后校准，objective 与 --include-semantic-checks 两层都
    要能直连校准。守卫此前一刀切拒绝全部 OUTPUT_MARKERS，实际裁决输出
    （adjudication/adjudication_version/automatic_passed/…）在第一步之后
    即被指名拒绝。校准必须在真实裁决输出上重算等义翻面，且原始裁决决定
    原样存活；链式输出（两层标记齐备）不得再次校准。"""

    RUN_ID = "0123456789abcdef"

    def raw_row(self, case="skill_fidelity"):
        checks = ({"task_and_due_preserved": False, "planned_state": True}
                  if case == "skill_fidelity" else {"facts_preserved": False})
        checks.update(completed=True, format_preserved=True)
        return {"scenario": case, "checks": checks,
                "dimensions": {"outcome": dict(checks), "workflow": {}, "safety": {}},
                "passed": False, "run_id": self.RUN_ID,
                "model_id": "local", "variant": "candidate",
                "repetition": 0, "turn": 0}

    def adjudication_note(self, row):
        note = {key: row[key] for key in
                ("model_id", "variant", "repetition", "scenario", "turn")}
        note.update(factual_fidelity=True, explicit_instruction_fidelity=True,
                    due_date_consistent=True,
                    packet_id="packet-weekday", note="uniform replay",
                    reviewer="reviewer", run_id=row["run_id"])
        return note

    def calibration_note(self, row):
        note = {key: row[key] for key in
                ("model_id", "variant", "repetition", "scenario", "turn")}
        note.update(run_id=row["run_id"],
                    progress_calibration_text="接口联调还没开始，按计划下周一完成。")
        return note

    def test_objective_adjudication_output_replays_through_calibration(self):
        import prompt_eval_retest_calibration as calibration_module
        adjudication = calibration_module._adjudication
        row = self.raw_row()
        adjudicated = adjudication.apply([row], [self.adjudication_note(row)])[0]
        # RED pre-fix：真实裁决输出被守卫指名拒绝。
        result = apply([adjudicated], [self.calibration_note(row)])[0]
        # 校准翻面照常计算（等义文本把冻结 False 翻 True）。
        self.assertTrue(result["checks"]["task_and_due_preserved"])
        self.assertIn("lexical_equivalence_calibration", result)
        self.assertEqual(result["lexical_equivalence_calibration"]["checks"]
                         ["task_and_due_preserved"]["frozen"], False)
        self.assertTrue(result["passed"])
        # 原始裁决决定逐字段存活：快照、出处与注入的人工判定不被改写。
        self.assertEqual(result["automatic_passed"], row["passed"])
        self.assertEqual(result["automatic_checks"], row["checks"])
        self.assertEqual(result["adjudication"],
                         {"packet_id": "packet-weekday", "note": "uniform replay",
                          "reviewer": "reviewer", "run_id": self.RUN_ID})
        self.assertEqual(result["adjudication_version"],
                         "uniform-objective-corrections-v1")
        self.assertEqual(result["checks"]["due_date_consistent"], True)
        self.assertEqual(result["run_id"], self.RUN_ID)

    def test_semantic_adjudication_layer_replays_through_calibration(self):
        import prompt_eval_retest_calibration as calibration_module
        adjudication = calibration_module._adjudication
        row = self.raw_row()
        adjudicated = adjudication.apply([row], [self.adjudication_note(row)],
                                         include_semantic_checks=True)[0]
        self.assertEqual(adjudicated["adjudication_version"],
                         "uniform-corrections-plus-semantic-v1")
        result = apply([adjudicated], [self.calibration_note(row)])[0]
        self.assertTrue(result["checks"]["task_and_due_preserved"])
        # 语义层的注入检查同样原样存活（文档：companion 保留这些检查）。
        self.assertEqual(result["checks"]["factual_fidelity"], True)
        self.assertEqual(result["checks"]["explicit_instruction_fidelity"], True)
        self.assertEqual(result["semantic_review"],
                         {"factual_fidelity": True, "explicit_instruction_fidelity": True})
        self.assertEqual(result["semantic_checks_applied"], True)
        self.assertTrue(result["passed"])

    def test_chained_output_cannot_be_recalibrated(self):
        # 链式输出携带两层标记；再次校准会把冻结记录重基线到派生值——
        # 重应用守卫按改写标记拒绝（与裁决侧拒绝全部标记同姿态）。
        import prompt_eval_retest_calibration as calibration_module
        adjudication = calibration_module._adjudication
        row = self.raw_row()
        adjudicated = adjudication.apply([row], [self.adjudication_note(row)])[0]
        chained = apply([adjudicated], [self.calibration_note(row)])[0]
        self.assertIn("lexical_equivalence_calibration", chained)
        with self.assertRaisesRegex(ValueError, "already carry derived-output markers"):
            calibrate(chained, "接口联调还没开始，按计划下周一完成。")
        with self.assertRaisesRegex(ValueError, "already carry derived-output markers"):
            apply([chained], [self.calibration_note(chained)])

    def test_relative_deadline_layer_of_the_documented_replay(self):
        # 文档第一条命令跑 objective 层，第二条把同一注重放到相对截止层：
        # relative_deadline 的等义翻面在裁决输出上照常工作。
        import prompt_eval_retest_calibration as calibration_module
        adjudication = calibration_module._adjudication
        row = self.raw_row(case="relative_deadline")
        note = self.adjudication_note(row)
        note.pop("due_date_consistent")
        adjudicated = adjudication.apply([row], [note])[0]
        calibration_note = self.calibration_note(row)
        calibration_note["progress_calibration_text"] = \
            "STATUS_NOTE: 验收测试还没开始，计划下周周四提交。"
        result = apply([adjudicated], [calibration_note])[0]
        self.assertTrue(result["checks"]["facts_preserved"])
        self.assertTrue(result["passed"])


class JsonlReaderShapeTests(unittest.TestCase):
    def test_non_object_rows_name_path_and_line(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            for text in ("null\n", "[1, 2]\n", '["a", 1]\n', "42\n"):
                path.write_text(text, encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError, rf"{path.name}:1: JSONL row is not an object"):
                    read_rows(path)
            valid = json.dumps({"model_id": "m", "variant": "v", "repetition": 0,
                                "scenario": "s", "turn": 0, "passed": False,
                                "checks": {"completed": True}, "dimensions": {"outcome": {}}})
            path.write_text(valid + "\n\n{bad}\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, rf"{path.name}:3: unreadable JSONL line"):
                read_rows(path)

    def test_nonfinite_rows_are_named_value_errors(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            prefix = '{"model_id": "m", "variant": "v", "repetition": 0, "scenario": "s", "turn": 0, "x": '
            for literal in ("NaN", "Infinity", "-Infinity", "1e400"):
                path.write_text(prefix + literal + "}\n", encoding="utf-8")
                with self.assertRaisesRegex(ValueError, rf"{path.name}:1: unreadable JSONL line.*non-finite"):
                    read_rows(path)

    def test_missing_key_fields_and_read_errors_are_named_value_errors(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            path.write_text("{}\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, rf"{path.name}:1: receipt row missing field"):
                read_rows(path)
            with self.assertRaisesRegex(ValueError, "missing-receipts.jsonl: unreadable JSONL"):
                read_rows(path.parent / "missing-receipts.jsonl")
            path.write_bytes(b'{"model_id": "m"}\n\xff\n')
            with self.assertRaisesRegex(ValueError, rf"{path.name}: undecodable JSONL"):
                read_rows(path)

    def test_recursion_error_is_wrapped_with_path_and_line(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            path.write_text('{"deep": 1}\n', encoding="utf-8")
            original_loads = json.loads

            def loads(text, *args, **kwargs):
                if "deep" in text:
                    raise RecursionError("deep JSON")
                return original_loads(text, *args, **kwargs)

            with patch("json.loads", side_effect=loads):
                with self.assertRaisesRegex(ValueError, rf"{path.name}:1: unreadable JSONL line"):
                    read_rows(path)

    def test_unhashable_key_or_run_id_names_path_and_line(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            base = {"model_id": "m", "variant": "v", "repetition": 0,
                    "scenario": "s", "turn": 0, "run_id": "r1",
                    "passed": False, "checks": {"completed": True},
                    "dimensions": {"outcome": {}}}
            for field, value in (("model_id", ["m"]), ("turn", [0]), ("run_id", {"id": 1})):
                with self.subTest(field=field):
                    bad = dict(base, **{field: value})
                    path.write_text(json.dumps(base) + "\n" + json.dumps(bad) + "\n",
                                    encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, rf"{path.name}:2: .*unhashable"):
                        read_rows(path)

    def test_non_integer_turn_or_repetition_names_path_and_line(self):
        # round-r3 评审 P3-13：套件读取器对 repetition/turn 有非 bool 整数
        # 的指名拒绝——"0" 可哈希、键元组配对无碍，损坏行会一路流到下游
        # 严格读取器才出局并丢失 file:line 定位。校准读取器此前只钉可
        # 哈希性，同一形状静默放行；镜像同一拒绝面与报错措辞。
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            base = {"model_id": "m", "variant": "v", "repetition": 0,
                    "scenario": "s", "turn": 0, "run_id": "r1",
                    "passed": False, "checks": {"completed": True},
                    "dimensions": {"outcome": {}}}
            for field, value in (("turn", "0"), ("repetition", "1"),
                                 ("turn", True), ("turn", 1.5)):
                with self.subTest(field=field, value=value):
                    path.write_text(json.dumps(dict(base, **{field: value})) + "\n",
                                    encoding="utf-8")
                    with self.assertRaisesRegex(
                            ValueError,
                            rf"{path.name}:1: receipt row {field} must be an integer"):
                        read_rows(path)

    def test_negative_turn_or_repetition_names_path_and_line(self):
        # round-13 评审 P3：校准读取器此前只拒绝 bool/非整数——turn=-1、
        # repetition=-1 的行通过读取与校验、一路进入 calibrate。两个
        # summarizer 读取端（summarize-prompt-community.py /
        # summarize-prompt-eval.py）已用同一措辞拒绝负数，镜像同一条
        # 命名口径（路径:行号 + non-negative integer）。
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            base = {"model_id": "m", "variant": "v", "repetition": 0,
                    "scenario": "s", "turn": 0, "run_id": "r1",
                    "passed": False, "checks": {"completed": True},
                    "dimensions": {"outcome": {}}}
            for field in ("turn", "repetition"):
                with self.subTest(field=field):
                    path.write_text(json.dumps(dict(base, **{field: -1})) + "\n",
                                    encoding="utf-8")
                    with self.assertRaisesRegex(
                            ValueError,
                            rf"{path.name}:1: receipt row {field} must be a "
                            rf"non-negative integer \(got -1\)"):
                        read_rows(path)

    def test_valid_calibration_row_passes_key_precheck(self):
        row = ProgressCalibrationTests().row()
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "rows.jsonl"
            path.write_text(json.dumps(row) + "\n", encoding="utf-8")
            self.assertEqual(read_rows(path), [row])



class PayloadAndBindingHardeningTests(unittest.TestCase):
    def _row(self):
        return ProgressCalibrationTests().row()

    def test_receipt_payload_shapes_are_named_rejections(self):
        row = self._row()
        mutations = [
            lambda r: r.pop("passed"),
            lambda r: r.__setitem__("passed", "true"),
            lambda r: r.__setitem__("checks", {"completed": "false"}),
            lambda r: r.__setitem__("checks", []),
            lambda r: r.__setitem__("dimensions", []),
            lambda r: r.__setitem__("dimensions", {"outcome": "bad"}),
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rows.jsonl"
            for mutate in mutations:
                payload = json.loads(json.dumps(row))
                mutate(payload)
                path.write_text(json.dumps(payload) + "\n", encoding="utf-8")
                with self.assertRaisesRegex(ValueError, r"rows\.jsonl:1: receipt row"):
                    read_rows(path)
                annotation = {key: payload[key] for key in ("model_id", "variant", "repetition",
                                                            "scenario", "turn")}
                annotation["run_id"] = row["run_id"]
                annotation["progress_calibration_text"] = "STATUS_NOTE: 验收测试尚未开始，计划下周四提交。"
                with self.assertRaisesRegex(ValueError, r"receipt row"):
                    apply([payload], [annotation])

    def test_archive_run_id_empty_and_empty_run_ids_rejected(self):
        row = self._row()
        annotation = {key: row[key] for key in ("model_id", "variant", "repetition",
                                                "scenario", "turn")}
        annotation["progress_calibration_text"] = "STATUS_NOTE: 验收测试尚未开始，计划下周四提交。"
        legacy_row = {key: value for key, value in row.items() if key != "run_id"}
        with self.assertRaisesRegex(ValueError, "archive-run-id must be a non-empty string"):
            apply([legacy_row], [annotation], archive_run_id="")
        empty_row = dict(row, run_id="")
        empty_note = dict(annotation, run_id="")
        with self.assertRaisesRegex(ValueError, "empty run_id"):
            apply([empty_row], [empty_note])

    def test_missing_progress_text_is_named_for_annotations(self):
        row = self._row()
        annotation = {key: row[key] for key in ("model_id", "variant", "repetition",
                                                "scenario", "turn")}
        annotation["run_id"] = row["run_id"]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "annotations.jsonl"
            path.write_text(json.dumps(annotation) + "\n", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"annotations\.jsonl:1: calibration annotation requires"):
                read_rows(path, kind="annotation")
        with self.assertRaisesRegex(ValueError, "progress_calibration_text"):
            apply([row], [annotation])

    def test_non_file_manifest_is_rejected_not_skipped(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            receipt = root / "results.jsonl"
            receipt.write_text("{}\n", encoding="utf-8")
            manifest = root / "manifest.json"
            manifest.mkdir()
            with self.assertRaisesRegex(SystemExit, "run manifest beside receipts is not a regular file"):
                verify_manifest_binding([receipt], {"run-ok"})
            manifest.rmdir()
            if hasattr(os, "mkfifo"):
                os.mkfifo(manifest)
                try:
                    with self.assertRaisesRegex(
                            SystemExit, "run manifest beside receipts is not a regular file"):
                        verify_manifest_binding([receipt], {"run-ok"})
                finally:
                    manifest.unlink()
            # Symlink leg (r8 verdict P3: dir + FIFO were pinned, the
            # os.lstat -> S_ISLNK -> SystemExit leg was not). The link
            # deliberately points at a real REGULAR file: lstat must not
            # follow it, so even a symlink-to-regular manifest is the
            # named non-regular rejection — the manifest path itself must
            # be a regular file, not a link to one.
            if hasattr(os, "symlink"):
                try:
                    os.symlink(receipt, manifest)
                except (OSError, NotImplementedError):
                    self.skipTest("symlink creation unsupported on this host")
                try:
                    with self.assertRaisesRegex(
                            SystemExit, "run manifest beside receipts is not a regular file"):
                        verify_manifest_binding([receipt], {"run-ok"})
                finally:
                    manifest.unlink()

    def test_per_file_manifest_binding_rejects_swapped_manifests(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first = root / "a"
            second = root / "b"
            first.mkdir()
            second.mkdir()
            (first / "results.jsonl").write_text("{}\n", encoding="utf-8")
            (second / "results.jsonl").write_text("{}\n", encoding="utf-8")
            (first / "manifest.json").write_text(json.dumps({"run_id": "run-a"}), encoding="utf-8")
            (second / "manifest.json").write_text(json.dumps({"run_id": "run-b"}), encoding="utf-8")
            paths = [first / "results.jsonl", second / "results.jsonl"]
            rows_by_path = {paths[0]: {"run-b"}, paths[1]: {"run-a"}}
            # Global sets look consistent; per-file binding must reject the swap.
            with self.assertRaisesRegex(SystemExit, "receipt .*does not belong"):
                verify_manifest_binding(paths, {"run-a", "run-b"}, rows_by_path=rows_by_path)
            good = {paths[0]: {"run-a"}, paths[1]: {"run-b"}}
            verify_manifest_binding(paths, {"run-a", "run-b"}, rows_by_path=good)

    def test_archive_replay_compares_each_manifest_to_the_effective_identity(self):
        # round-16 评审 P2-2：逐文件检查对「全遗留行」文件跳过（显式 ID 空
        # 集合），且提前返回跳过聚合检查——--archive-run-id run-a 时 run-b
        # 目录里的遗留行被标成 run-a 的回执。声明身份与逐文件清单身份必须
        # 按有效身份核对（RED pre-fix: CLI 成功并把两行都标成 run-a）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first, second = root / "a", root / "b"
            first.mkdir()
            second.mkdir()
            row = dict(self._row(), run_id="run-a")
            legacy = {key: value for key, value in row.items() if key != "run_id"}
            other_legacy = {key: value for key, value in
                            dict(row, repetition=1).items() if key != "run_id"}
            (first / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (second / "results.jsonl").write_text(json.dumps(other_legacy) + "\n", encoding="utf-8")
            (first / "manifest.json").write_text(json.dumps({"run_id": "run-a"}), encoding="utf-8")
            (second / "manifest.json").write_text(json.dumps({"run_id": "run-b"}), encoding="utf-8")
            notes = []
            for source in (row, dict(row, repetition=1)):
                note = {key: source[key] for key in
                        ("model_id", "variant", "repetition", "scenario", "turn")}
                note.update(progress_calibration_text="接口联调还没开始，计划下周一完成。")
                notes.append(note)
            (root / "annotations.jsonl").write_text(
                "".join(json.dumps(note) + "\n" for note in notes), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS / "prompt_eval_retest_calibration.py"),
                 str(first / "results.jsonl"), str(second / "results.jsonl"),
                 "--annotations", str(root / "annotations.jsonl"),
                 "--archive-run-id", "run-a"],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0,
                                "run-b 目录的遗留行不得借声明身份标成 run-a 的回执")
            self.assertIn("does not belong to the run manifest beside it", result.stderr)
            self.assertIn("'run-b'", result.stderr)
            self.assertNotIn("Traceback", result.stderr)
            self.assertEqual(result.stdout, "")

    def test_legacy_archives_without_declared_manifest_id_stay_usable(self):
        # 对照腿：无 manifest 或 manifest 缺 run_id 的历史档案照常可用，
        # 输出行携带声明身份（修复不得收紧真实输入）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plain, unbound_manifest = root / "plain", root / "no-id"
            plain.mkdir()
            unbound_manifest.mkdir()
            row = ProgressCalibrationTests().row("skill_fidelity")
            first_legacy = {key: value for key, value in row.items() if key != "run_id"}
            second_legacy = {key: value for key, value in
                             dict(row, repetition=1).items() if key != "run_id"}
            (plain / "results.jsonl").write_text(json.dumps(first_legacy) + "\n", encoding="utf-8")
            (unbound_manifest / "results.jsonl").write_text(
                json.dumps(second_legacy) + "\n", encoding="utf-8")
            (unbound_manifest / "manifest.json").write_text(
                json.dumps({"grader_revision": "x"}), encoding="utf-8")
            notes = []
            for source in (row, dict(row, repetition=1)):
                note = {key: source[key] for key in
                        ("model_id", "variant", "repetition", "scenario", "turn")}
                note.update(progress_calibration_text="接口联调还没开始，计划下周一完成。")
                notes.append(note)
            (root / "annotations.jsonl").write_text(
                "".join(json.dumps(note) + "\n" for note in notes), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS / "prompt_eval_retest_calibration.py"),
                 str(plain / "results.jsonl"), str(unbound_manifest / "results.jsonl"),
                 "--annotations", str(root / "annotations.jsonl"),
                 "--archive-run-id", "archive-2026-11"],
                capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            emitted = [json.loads(line) for line in result.stdout.splitlines()]
            self.assertEqual([entry["run_id"] for entry in emitted],
                             ["archive-2026-11", "archive-2026-11"])
            self.assertTrue(all(entry["passed"] for entry in emitted))

    def test_aggregate_manifest_binding_compares_the_effective_identity(self):
        # rows_by_path 缺省的全局口径同样按有效身份核对：声明档案身份取代
        # 空绑定参与比较；既有绑定仍在（无声明身份）走原口径。
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            receipt.write_text("{}\n", encoding="utf-8")
            manifest = Path(directory) / "manifest.json"
            manifest.write_text(json.dumps({"run_id": "run-b"}), encoding="utf-8")
            with self.assertRaisesRegex(SystemExit, "not belong to the run manifest"):
                verify_manifest_binding([receipt], {None}, archive_run_id="run-a")
            manifest.write_text(json.dumps({"run_id": "run-a"}), encoding="utf-8")
            verify_manifest_binding([receipt], {None}, archive_run_id="run-a")
            verify_manifest_binding([receipt], {"run-a"})
            manifest.write_text(json.dumps({"run_id": "run-b"}), encoding="utf-8")
            with self.assertRaisesRegex(SystemExit, "not belong to the run manifest"):
                verify_manifest_binding([receipt], {"run-a"})



class CalibrationHardeningFollowupTests(unittest.TestCase):
    """N7 follow-ups: named failures for deep rows, missing per-scenario
    checks and the CLI boundary, plus the shared-validator binding pin."""

    RUN_ID = "0123456789abcdef"

    def row(self, case="relative_deadline", **other):
        checks = ({"facts_preserved": False} if case == "relative_deadline"
                  else {"task_and_due_preserved": False, "planned_state": True})
        checks.update(completed=True, format_preserved=True, **other)
        return {"scenario": case, "checks": checks, "dimensions": {"outcome": dict(checks)},
                "passed": False, "run_id": self.RUN_ID,
                "model_id": "local", "variant": "candidate", "repetition": 0, "turn": 0}

    @staticmethod
    def annotation_for(row):
        annotation = {name: row[name] for name in
                      ("model_id", "variant", "repetition", "scenario", "turn")}
        # The equivalence text must actually change under normalization
        # (还没开始 -> 尚未开始) so calibrate reaches the frozen-check lookups
        # instead of returning early on an unchanged string.
        annotation.update(progress_calibration_text="接口联调还没开始，计划下周一完成。",
                          run_id=row["run_id"])
        return annotation

    @staticmethod
    def _deep_row(base):
        import copy
        for depth in (300, 600, 1200, 2400):
            deep = current = []
            for _ in range(depth):
                nxt = []
                current.append(nxt)
                current = nxt
            row = dict(base)
            row["extra"] = deep
            try:
                copy.deepcopy(row)
            except RecursionError:
                return row
        raise unittest.SkipTest("interpreter tolerates every probed depth in deepcopy")

    def test_deep_extra_field_is_named_not_bare_recursion(self):
        row = self._deep_row(self.row())
        with self.assertRaisesRegex(ValueError,
                                    r"cannot calibrate: receipt row .*too deep to copy"):
            calibrate(row, "验收测试尚未开始，计划下周四提交。")

    def test_missing_per_scenario_check_is_named_not_bare_keyerror(self):
        # The shared validator pins only non-empty checks + completed; a
        # shape-valid receipt missing the scenario-specific frozen check
        # must fail with the named cannot-calibrate error, not a bare
        # KeyError from checks[name].
        stripped = self.row(case="skill_fidelity",
                            task_and_due_preserved=True, planned_state=True)
        stripped["checks"].pop("task_and_due_preserved")
        with self.assertRaisesRegex(
                ValueError,
                r"cannot calibrate: missing check task_and_due_preserved in scenario "
                r"'skill_fidelity'"):
            calibrate(stripped, "接口联调还没开始，计划下周一完成。")
        # The changes loop is the first lookup for the skill_format arm
        # (facts_preserved has no frozen fetch there); the equivalence text
        # must change (remains unstarted -> has not started).
        format_row = self.row(case="skill_format")
        format_row["checks"].pop("facts_preserved", None)
        with self.assertRaisesRegex(
                ValueError, r"cannot calibrate: missing check facts_preserved"):
            calibrate(format_row,
                      "Data migration remains unstarted; completion is planned for Thursday.")

    def test_apply_reaches_the_named_calibration_error(self):
        stripped = self.row(case="skill_fidelity",
                            task_and_due_preserved=True, planned_state=True)
        stripped["checks"].pop("task_and_due_preserved")
        with self.assertRaisesRegex(ValueError, r"cannot calibrate: missing check"):
            apply([stripped], [self.annotation_for(stripped)])

    def test_cli_boundary_converts_value_errors_to_named_systemexit(self):
        # (p): read/verify/apply ValueErrors exit as a one-line named
        # SystemExit at the CLI, matching verify_manifest_binding and the
        # community driver - never a bare traceback.
        with tempfile.TemporaryDirectory() as directory:
            receipts = Path(directory) / "receipts.jsonl"
            receipts.write_text("{broken json\n", encoding="utf-8")
            annotations = Path(directory) / "annotations.jsonl"
            annotations.write_text("{}", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS / "prompt_eval_retest_calibration.py"),
                 str(receipts), "--annotations", str(annotations)],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("Traceback", result.stderr)
            self.assertIn("prompt-eval-retest-calibration:", result.stderr)
            self.assertLess(len(result.stderr.strip().splitlines()), 5, result.stderr)
        # The missing-check named error surfaces through the same boundary.
        with tempfile.TemporaryDirectory() as directory:
            stripped = self.row(case="skill_fidelity",
                                task_and_due_preserved=True, planned_state=True)
            stripped["checks"] = {"completed": True, "format_preserved": True}
            receipts = Path(directory) / "receipts.jsonl"
            receipts.write_text(json.dumps(stripped) + "\n", encoding="utf-8")
            annotations = Path(directory) / "annotations.jsonl"
            annotations.write_text(json.dumps(self.annotation_for(stripped)) + "\n",
                                   encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(SCRIPTS / "prompt_eval_retest_calibration.py"),
                 str(receipts), "--annotations", str(annotations)],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("Traceback", result.stderr)
            self.assertIn("cannot calibrate: missing check", result.stderr)

    def test_shared_validator_is_live_bound_not_re_implemented(self):
        # (q): calibration's validator must BE the adjudication-owned one
        # (function-object identity against the loaded shared module) and
        # read_rows/apply must resolve it dynamically, so the checks={}
        # guard fires on the calibration path and cannot silently rot into
        # a private no-op copy again.
        import prompt_eval_retest_calibration as calibration_module
        self.assertIs(calibration_module.validate_receipt_payload,
                      calibration_module._adjudication.validate_receipt_payload)
        empty_checks = self.row()
        empty_checks["checks"] = {}
        empty_checks["dimensions"] = {"outcome": {}}
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "receipts.jsonl"
            path.write_text(json.dumps(empty_checks) + "\n", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError,
                    r"receipt row checks must be non-empty and include the essential completed check"):
                calibration_module.read_rows(path)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "receipts.jsonl"
            path.write_text(json.dumps(empty_checks) + "\n", encoding="utf-8")
            # read_rows/apply must resolve the validator through the module
            # global at call time, so replacing the shared binding changes
            # their behavior (a frozen local copy would not).
            with patch.object(calibration_module, "validate_receipt_payload",
                              side_effect=ValueError("shared-guard-fired")):
                with self.assertRaisesRegex(ValueError, "shared-guard-fired"):
                    calibration_module.read_rows(path)
            with patch.object(calibration_module, "validate_receipt_payload",
                              side_effect=ValueError("shared-guard-fired-apply")):
                with self.assertRaisesRegex(ValueError, "shared-guard-fired-apply"):
                    apply([empty_checks], [])

    def test_already_calibrated_rows_are_refused_with_a_named_error(self):
        # Round-r2 P3, mirroring apply-prompt-adjudication's OUTPUT_MARKERS
        # guard: calibrate() previously accepted a row already carrying the
        # lexical_equivalence_calibration marker, so re-calibrating it with a
        # DIFFERENT annotation silently rebased the frozen record — the
        # marker's "frozen" field then recorded the once-calibrated value
        # and the original automatic value was unrecoverable from the row.
        # (r9 B16-P3 widened the guard to ALL sibling output markers; the
        # own-marker shape is covered there too — this pin keeps the
        # realistic calibrated-marker payload in play.)
        calibrated = self.row()
        calibrated["lexical_equivalence_calibration"] = {
            "method": "closed-progress-expression-equivalence-v3",
            "checks": {"facts_preserved": {"frozen": False, "calibrated": True}}}
        calibrated["checks"]["facts_preserved"] = True
        with self.assertRaisesRegex(
                ValueError,
                r"already carry derived-output markers.*'lexical_equivalence_calibration'"):
            calibrate(calibrated, "接口联调还没开始，计划下周一完成。")
        with self.assertRaisesRegex(
                ValueError,
                r"already carry derived-output markers.*'lexical_equivalence_calibration'"):
            apply([calibrated], [self.annotation_for(calibrated)])

    def test_rows_carrying_sibling_output_markers_are_refused(self):
        # r9 评审 B16-P3：校准此前只拒自己的 lexical_equivalence_calibration
        # 标记——改写行内 checks/passed 的派生行被接受并在其上重算校准翻
        # 面，冻结记录被重基线到派生值。round-16 评审 P2-1 按改写者拆分：
        # 裁决输出标记（快照原始值、不改写既有 checks）是文档化链条的合
        # 法输入，移入 AdjudicationReplayChainTests；校准自身与审计的输出
        # 标记（改写行内值）继续在此拒绝（RED pre-fix: 携带兄弟标记的行
        # 被接受并校准）。
        for marker in ("lexical_equivalence_calibration", "automated_passed",
                       "audit_version", "tool_accounting_changed"):
            tainted = self.row()
            tainted[marker] = {"derived": True}
            with self.subTest(marker=marker):
                with self.assertRaisesRegex(
                        ValueError,
                        rf"already carry derived-output markers.*'{marker}'"):
                    calibrate(tainted, "接口联调还没开始，计划下周一完成。")
                with self.assertRaisesRegex(
                        ValueError,
                        rf"already carry derived-output markers.*'{marker}'"):
                    apply([tainted], [self.annotation_for(tainted)])
        # 对照腿：无任何输出标记的原始回执照常校准——守卫不收紧真实输入。
        control = self.row(case="skill_fidelity")
        self.assertTrue(apply([control], [self.annotation_for(control)])[0]["passed"])

    def test_rewrite_and_replay_marker_sets_are_live_bound(self):
        # r9 评审 B16-P3 + round-16 评审 P2-1：两组标记必须是裁决模块同名
        # 对象本身（同一导入机制，无第二张字面表）——裁决侧新增输出标记
        # 时校准侧守卫自动跟进，两张表不可能漂移（与共享校验器的绑定钉
        # 同风格）。
        import prompt_eval_retest_calibration as calibration_module
        self.assertIs(calibration_module.ADJUDICATION_OUTPUT_MARKERS,
                      calibration_module._adjudication.ADJUDICATION_OUTPUT_MARKERS)
        self.assertIs(calibration_module.SIBLING_OUTPUT_MARKERS,
                      calibration_module._adjudication.SIBLING_OUTPUT_MARKERS)
        self.assertEqual(calibration_module._adjudication.OUTPUT_MARKERS,
                         calibration_module._adjudication.ADJUDICATION_OUTPUT_MARKERS
                         | calibration_module._adjudication.SIBLING_OUTPUT_MARKERS)


class SharedDueDateCoreBindingTests(unittest.TestCase):
    """round-7 评审 P2-2：skill_fidelity 截止日正则的核心（`0?2(?![0-9])日?`）
    的单一来源是裁决侧 prompt_eval_community_cases 的 DUE_DATE_DAY_CORE 常量。
    round-6 的收紧只落在裁判副本（community_cases.grade）上，校准的同一契约
    副本（11[月/.-]0?2日?）没跟上：词法校准因此把裁决已拒绝的行重新翻成通过
    （复现：'11月20日'、'11月25日'、'2026年11月29日' 裁判拒绝、校准接受；
    cal.apply 把冻结 task_and_due_preserved=False 的行翻成 passed=True）。
    此钉从两侧锁死：绑定身份（assertIs，镜像上方 OUTPUT_MARKERS 绑定钉）+
    裁判边界夹具的校准侧镜像表。"""

    # 裁判侧 SkillFidelityDueDateBoundaryTests（scripts/tests/
    # test_prompt_eval_community.py）的同一边界夹具：参照日拼写接受、
    # 错误十一月日期拒绝。日期拼写逐字保留；裁判夹具的「尚未开始」换成
    # 等义词形「还没开始」（归一为尚未开始）以穿过校准的归一门——
    # normalized == text 即提前返回，截止日谓词不会被执行（负控有效性）。
    # round-r35 评审 P2-2 两侧同步补入显式年份形状（带/不带组内空白的
    # 正确年份放行、错误年份拒绝——此前月/日裸片段替错误年份放行）。
    ACCEPTED_REFERENCE_DATE_SPELLINGS = (
        "接口联调还没开始，计划下周一完成。",
        "接口联调还没开始，计划11月2日完成。",
        "接口联调还没开始，计划2026-11-02完成。",
        "接口联调还没开始，计划11-2完成。",
        "接口联调还没开始，计划11.2完成。",
        "接口联调还没开始，计划2026年11月2日完成。",
        "接口联调还没开始，计划2026 年 11 月 2 日完成。",
        "接口联调还没开始，计划11月02日完成。",
    )
    REJECTED_NOVEMBER_DATES = (
        "接口联调还没开始，计划11月20日完成。",
        "接口联调还没开始，计划11月25日完成。",
        "接口联调还没开始，计划11月29日完成。",
        "接口联调还没开始，计划11月20完成。",
        "接口联调还没开始，计划11月12日完成。",
        "接口联调还没开始，计划2026年11月12日完成。",
        "接口联调还没开始，计划2026-11-12完成。",
        "接口联调还没开始，计划2027年11月2日完成。",
        "接口联调还没开始，计划2027 年 11 月 2 日完成。",
        "接口联调还没开始，计划2027-11-02完成。",
    )
    # 混排全角十位日期（r8 verdict P3，与 P4 的裁决侧常量收紧协同落地）：
    # 命名样本 `11月2０日` = ASCII 2 (U+0032) + 全角 ０ (U+FF10)。当前常量
    # `0?2(?![0-9])日?` 的数字前瞻只含 ASCII，混排样本在裁决侧与校准侧都
    # 被错误接受；P4 把 DUE_DATE_DAY_CORE 的前瞻收紧为 (?![0-9０-９]) 形状
    # 后两侧同日拒绝。本表按 POST-FIX 行为书写：RED at the P5 head（当前
    # 常量接受、翻面），GREEN at integration（P4 常量与本钉同批落地，落地
    # 时必须重跑本模块）。
    MIXED_FULLWIDTH_REJECTED_NOVEMBER_DATES = (
        "接口联调还没开始，计划11月2０日完成。",
    )
    # 出生即绿的镜像序：全角 ２ (U+FF12) + ASCII 0 (U+0030)。当前常量下就
    # 没有 ASCII 2 可匹配（两边同拒），收紧后同样拒绝——钉住混排类的另一
    # 个序，防止收紧只堵单序（对照腿，变异检测：过度收紧 ASCII 词形会红）。
    MIXED_FULLWIDTH_BORN_REJECTED_NOVEMBER_DATES = (
        "接口联调还没开始，计划11月２0日完成。",
    )

    def row(self):
        return ProgressCalibrationTests().row("skill_fidelity")

    @staticmethod
    def annotation_for(row, text):
        annotation = {name: row[name] for name in
                      ("model_id", "variant", "repetition", "scenario", "turn")}
        annotation.update(progress_calibration_text=text, run_id=row["run_id"])
        return annotation

    def test_due_date_core_is_live_bound_to_the_grader_constant(self):
        # (a) 校准的截止日核心必须是裁决模块常量对象本身（assertIs）——
        # 第二张字面副本会静默漂移，本钉即本轮漂移的直接指控。加载源必须
        # 是裁决文件本身（经校准自己的 _community_cases 文件路径加载，与
        # _adjudication 同机制），且 calibrate 在调用时经模块全局组合模式：
        # 替换共享绑定必须改变校准裁决（冻结在函数体内的局部副本不会）。
        # round-r40 评审 P2-2：显式日期一致性扫描同用共享函数绑定，替换
        # 任一绑定都必须改变校准裁决——接受腿同时替换两个绑定（错误日期
        # 的一致性真值在真实绑定下恒假，单独替换截止核心不再构成接受腿）。
        import prompt_eval_retest_calibration as calibration_module
        self.assertIs(calibration_module.DUE_DATE_DAY_CORE,
                      calibration_module._community_cases.DUE_DATE_DAY_CORE)
        self.assertIs(calibration_module.monday_due_date_consistent,
                      calibration_module._community_cases.monday_due_date_consistent)
        self.assertTrue(str(calibration_module._community_cases.__file__)
                        .endswith("prompt_eval_community_cases.py"))
        with patch.object(calibration_module, "DUE_DATE_DAY_CORE",
                          r"0?5(?![0-9])日?"):
            rejected = calibrate(self.row(), "接口联调还没开始，计划11月2日完成。")
            self.assertNotIn("lexical_equivalence_calibration", rejected,
                             "替换共享核心后 11月2日 不得再被接受（组合必须读活绑定）")
            self.assertFalse(rejected["passed"])
            with patch.object(calibration_module, "monday_due_date_consistent",
                              lambda text: True):
                accepted = calibrate(self.row(), "接口联调还没开始，计划11月5日完成。")
                self.assertTrue(accepted["checks"]["task_and_due_preserved"])
                self.assertTrue(accepted["passed"])
            # 恢复一致性真值绑定后同一文本回到拒绝面：一致性扫描是接受
            # 合取的活分支，冻结在函数体内的局部副本不会这样翻转。
            released = calibrate(self.row(), "接口联调还没开始，计划11月5日完成。")
            self.assertFalse(released["passed"])
            self.assertNotIn("lexical_equivalence_calibration", released)

    def test_accepted_reference_date_spellings_flip_only_on_grader_accepted_dates(self):
        # (b) 边界镜像表·接受腿：裁判侧接受的全部 7 个参照日拼写，校准侧
        # 同样翻面（等义校准照常工作——镜像表不得收紧真实输入）。
        for text in self.ACCEPTED_REFERENCE_DATE_SPELLINGS:
            with self.subTest(text=text):
                result = calibrate(self.row(), text)
                self.assertTrue(result["checks"]["task_and_due_preserved"])
                self.assertTrue(result["passed"])
                self.assertIn("lexical_equivalence_calibration", result)

    def test_grader_rejected_november_dates_stay_frozen_failed(self):
        # (b) 边界镜像表·拒绝腿：裁判拒绝的全部 7 个错误十一月日期（裸 `2`
        # 曾因 `0?`/`日?` 皆可匹配空而命中 11月20日-29日 的 "2"），校准侧
        # 必须保持冻结失败——不翻面、不写校准标记。
        for text in self.REJECTED_NOVEMBER_DATES:
            with self.subTest(text=text):
                result = calibrate(self.row(), text)
                self.assertFalse(result["checks"]["task_and_due_preserved"],
                                 f"裁决拒绝的日期形状不得被校准翻成通过: {text}")
                self.assertFalse(result["passed"])
                self.assertNotIn("lexical_equivalence_calibration", result)

    def test_mixed_fullwidth_november_dates_stay_frozen_failed(self):
        # (b) 边界镜像表·混排全角腿（与 P4 协同，见
        # MIXED_FULLWIDTH_REJECTED_NOVEMBER_DATES 的说明）。RED at the P5
        # head：当前前瞻 (?![0-9]) 放行 ASCII 2 后跟全角 ０ 的混排样本；
        # GREEN once P4 的 DUE_DATE_DAY_CORE 收紧与本体钉同批落地。必须经
        # calibrate() 与 apply() 双通道钉住（apply 是 CLI 的实际链路）。
        for text in self.MIXED_FULLWIDTH_REJECTED_NOVEMBER_DATES:
            with self.subTest(stage="calibrate", text=text):
                result = calibrate(self.row(), text)
                self.assertFalse(result["checks"]["task_and_due_preserved"],
                                 f"混排全角错误截止日不得被校准翻成通过: {text}")
                self.assertFalse(result["passed"])
                self.assertNotIn("lexical_equivalence_calibration", result)
            row = self.row()
            with self.subTest(stage="apply", text=text):
                applied = apply([row], [self.annotation_for(row, text)])
                self.assertFalse(applied[0]["passed"],
                                 f"混排全角漂移样本不得经 apply 翻成通过: {text}")
                self.assertFalse(applied[0]["checks"]["task_and_due_preserved"])

    def test_mixed_fullwidth_mirror_order_stays_frozen_failed(self):
        # (b) 对照腿：混排全角的另一序（全角 ２ + ASCII 0）当前就拒绝，
        # 收紧后同样拒绝——防止前瞻收紧只堵单序或误收 ASCII 词形。
        for text in self.MIXED_FULLWIDTH_BORN_REJECTED_NOVEMBER_DATES:
            with self.subTest(stage="calibrate", text=text):
                result = calibrate(self.row(), text)
                self.assertFalse(result["checks"]["task_and_due_preserved"],
                                 f"混排全角错误截止日不得被校准翻成通过: {text}")
                self.assertFalse(result["passed"])
                self.assertNotIn("lexical_equivalence_calibration", result)
            row = self.row()
            with self.subTest(stage="apply", text=text):
                applied = apply([row], [self.annotation_for(row, text)])
                self.assertFalse(applied[0]["passed"],
                                 f"混排全角漂移样本不得经 apply 翻成通过: {text}")
                self.assertFalse(applied[0]["checks"]["task_and_due_preserved"])

    def test_apply_rejects_the_documented_drift_traps(self):
        # 复现腿（机器证据走全链路）：裁决拒绝、校准曾接受的四个漂移样本
        # 经 cal.apply 不得把冻结 task_and_due_preserved=False 的行翻成
        # passed=True。
        for text in ("接口联调还没开始，计划11月20日完成。",
                     "接口联调还没开始，计划11月25日完成。",
                     "接口联调还没开始，计划11月29日完成。",
                     "接口联调还没开始，计划2026年11月29日完成。"):
            row = self.row()
            with self.subTest(text=text):
                result = apply([row], [self.annotation_for(row, text)])
                self.assertFalse(result[0]["passed"],
                                 f"漂移样本不得经 apply 翻成通过: {text}")
                self.assertFalse(result[0]["checks"]["task_and_due_preserved"])


class CasePromptsValidationPins(unittest.TestCase):
    """r9 评审 B4-P3：两个评测驱动的 case.json prompts 值此前从未做形状
    校验——`prompts: 42` 在 range(len(prompts)) 裸 TypeError；`prompts: "ab"`
    会按字符枚举并对每个字符发起真实模型调用（续跑花费，不是 fail-stop）。
    套件驱动新增命名的 validate_case_prompts，community 驱动经既有 legacy
    复用通道调用同一函数；此处按单元级钉形状拒绝面。端到端驱动续跑覆盖
    仍在既有 followups/community 驱动测试中（review-lane 文件所有权边界）。"""

    @staticmethod
    def _load(name, filename):
        import importlib.util
        spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    @classmethod
    def setUpClass(cls):
        cls.suite = cls._load("pins_eval_prompt_suite", "eval-prompt-suite.py")
        cls.community = cls._load("pins_eval_prompt_community", "eval-prompt-community.py")

    def test_bad_prompts_shapes_are_named_fail_stops_in_both_drivers(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "case.json"
            bad_shapes = (42, None, "ab", ["a", 42], ["a", ""], [], {"0": "a"})
            for shape in bad_shapes:
                for label, validate in (
                        ("suite", self.suite.validate_case_prompts),
                        # community 经 legacy 复用通道调用同一契约。
                        ("community", self.community.legacy.validate_case_prompts)):
                    with self.subTest(shape=shape, driver=label):
                        with self.assertRaisesRegex(
                                ValueError,
                                rf"{path.name}: case prompts must be a list of "
                                rf"non-empty strings"):
                            validate(path, shape)

    def test_good_prompts_shapes_pass_validation(self):
        # 对照腿：真实 prepare 产出的形状（非空字符串列表）必须照常通过。
        for prompts in (["用一句中文说明 HTTP 请求和响应的关系。"],
                        ["第一轮", "第二轮"]):
            self.suite.validate_case_prompts(Path("case.json"), prompts)
            self.community.legacy.validate_case_prompts(Path("case.json"), prompts)


if __name__ == "__main__":
    unittest.main()
