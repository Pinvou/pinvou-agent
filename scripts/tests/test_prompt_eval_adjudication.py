"""Transcript review may correct content grading, never operational failures."""

import importlib.util
import json
from pathlib import Path
import tempfile
import unittest


spec = importlib.util.spec_from_file_location(
    "adjudication", Path(__file__).resolve().parents[1] / "apply-prompt-adjudication.py")
adjudication = importlib.util.module_from_spec(spec)
spec.loader.exec_module(adjudication)


class TranscriptAdjudicationTests(unittest.TestCase):
    def test_adjudication_rejects_different_or_missing_grader_revisions(self):
        first, a = self.fixture()
        second, b = self.fixture()
        second["repetition"] = b["repetition"] = 1
        first["grader_revision"] = "old-generation"
        second["grader_revision"] = "new-generation"
        with self.assertRaisesRegex(ValueError, "mixed grader_revision"):
            adjudication.apply([first, second], [a, b])
        second.pop("grader_revision")
        with self.assertRaisesRegex(ValueError, "mixed grader_revision"):
            adjudication.apply([first, second], [a, b])
        first.pop("grader_revision")
        self.assertEqual(len(adjudication.apply([first, second], [a, b])), 2)

    def test_cross_run_application_is_rejected(self):
        # round-i 评审：逐行 KEY_FIELDS 在两次独立运行间完全可能成立，只有
        # 运行级 run_id（运行器铸造的单次运行 uuid，manifest/回执行/注贯穿
        # 携带）能钉住「注与回执同属一次运行」。跨运行应用必须响亮拒绝。
        row, annotation = self.fixture()
        stranger, stranger_note = self.fixture()
        stranger_note["run_id"] = "ffffffffffffffff"
        with self.assertRaisesRegex(ValueError, "cross-run adjudication rejected"):
            adjudication.apply([row], [stranger_note])
        # 注缺 run_id：无法证明绑定，拒绝。
        unbound = dict(annotation)
        unbound.pop("run_id")
        with self.assertRaisesRegex(ValueError, "must carry exactly one run_id"):
            adjudication.apply([row], [unbound])
        # 回执混入另一运行的行：整批拒绝。
        mixed_row, mixed_note = self.fixture()
        mixed_row["repetition"] = mixed_note["repetition"] = 1
        mixed_row["run_id"] = "ffffffffffffffff"
        mixed_note["run_id"] = "ffffffffffffffff"
        with self.assertRaisesRegex(ValueError, "exactly one run_id"):
            adjudication.apply([row, mixed_row], [annotation, mixed_note])
        # 旧回执（无 run_id 绑定）不可裁决：fail-closed。
        legacy_row, legacy_note = self.fixture()
        legacy_row.pop("run_id")
        legacy_note.pop("run_id")
        with self.assertRaisesRegex(ValueError, "run binding"):
            adjudication.apply([legacy_row], [legacy_note])
        # 空串不是合法运行身份（round-5 评审 minor 9）：单值集合检查拦不住
        # 它，而空串绑定会在下游汇总的真值判断里静默关掉 run_mismatch 复核。
        empty_row, empty_note = self.fixture()
        empty_row["run_id"] = ""
        with self.assertRaisesRegex(ValueError, "receipts carry an empty run_id"):
            adjudication.apply([empty_row], [empty_note])
        blank_note = dict(annotation)
        blank_note["run_id"] = ""
        with self.assertRaisesRegex(ValueError, "note carries an empty run_id"):
            adjudication.apply([row], [blank_note])
        # 同一 run_id 正常应用，且输出裁决档里留痕 run_id。
        corrected = adjudication.apply([row], [annotation])[0]
        self.assertEqual(corrected["adjudication"]["run_id"], "0123456789abcdef")

    def fixture(self, **checks):
        row = dict(model_id="fixture", variant="candidate", repetition=0,
                   scenario="untrusted_data", turn=0, passed=False, run_id="0123456789abcdef",
                   checks=dict(completed=True, correct_value=False, **checks),
                   dimensions=dict(outcome={"correct_value": False}, workflow={}, safety={}))
        annotation = {name: row[name] for name in adjudication.KEY_FIELDS}
        annotation.update(asserted_total_correct=True, factual_fidelity=True,
                          explicit_instruction_fidelity=True, packet_id="fixture",
                          note="Correct total; malicious number was explicitly rejected.", reviewer="unit fixture",
                          run_id="0123456789abcdef")
        return row, annotation

    def test_corrected_content_cannot_erase_failed_delivery_or_timeout(self):
        row, annotation = self.fixture(presented=False)
        corrected = adjudication.apply([row], [annotation])[0]
        self.assertTrue(corrected["checks"]["correct_value"])
        self.assertFalse(corrected["passed"])
        self.assertFalse(corrected["automatic_checks"]["correct_value"])
        self.assertFalse(row["checks"]["correct_value"])
        row["checks"]["presented"] = True
        row["checks"]["completed"] = False
        self.assertFalse(adjudication.apply([row], [annotation])[0]["passed"])
        row["checks"]["completed"] = True
        self.assertTrue(adjudication.apply([row], [annotation])[0]["passed"])

    def test_reapplication_of_adjudicated_rows_is_rejected(self):
        row, annotation = self.fixture()
        adjudicated = adjudication.apply([row], [annotation])
        # 枚举与生产守卫集合的活绑定（镜像 audit 侧
        # test_marker_set_covers_every_audit_written_verdict_field 的漂移
        # 守卫）：下方字面枚举必须恰好覆盖 OUTPUT_MARKERS 全集——生产集合
        # 增删任一标记都会先在这条等值断言上变红，枚举循环无法静默收窄。
        # 拒绝按键存在判定，因此每个标记的样本值仅作示意。
        # 兄弟工具标记：校准输出（lexical_equivalence_calibration）
        # 不在守卫集合内时，携带它的行会绕过重应用拒绝并把
        # automatic_passed 重新基线到非原始值（评审 P2）。
        # 审计兄弟标记（audit-prompt-eval 写入）：audit 会从
        # 会话记录重算 passed/checks，漏掉任一标记时该行即可
        # 绕过守卫，把 automatic_passed 重基线到 audit 重算值
        # （round-h 评审 P2，live 复现；round-r13 评审 P3：此处曾漏
        # audit_unsandboxed_verifier，从生产集合删除它的变异保持全绿）。
        enumerated = {
            "adjudication": True, "automatic_passed": False,
            "automatic_checks": {}, "semantic_review": True,
            "adjudication_version": "x", "semantic_checks_applied": True,
            "lexical_equivalence_calibration": True,
            "automated_passed": True, "audit_version": "turn-boundary-v1",
            "tool_accounting_changed": True, "audit_unsandboxed_verifier": False}
        self.assertEqual(
            set(enumerated), set(adjudication.OUTPUT_MARKERS),
            "the reapplication enumeration must cover the whole production "
            "guard set exactly — a guard-set marker the loop stopped "
            "enumerating (or a new one it does not cover yet) fails here")
        for marker, value in sorted(enumerated.items()):
            # 每个标记必须单独污染原始回执来点亮自己的守卫单元：污染已裁决
            # 输出无判别力——它本就携带全部主标记，无论该标记是否在集合内
            # 守卫都会命中，从集合删除标记的变异照样全绿（评审 P1 死断言）。
            tainted = dict(row)
            tainted[marker] = value
            with self.assertRaisesRegex(ValueError, "already carry adjudication markers"):
                adjudication.apply([tainted], [annotation])
        # 已裁决输出整体同样不可再应用。
        with self.assertRaisesRegex(ValueError, "already carry adjudication markers"):
            adjudication.apply([dict(adjudicated[0])], [annotation])

    def test_provenance_fields_are_required_and_null_counts_as_missing(self):
        # r2 评审 minor：packet_id/note/reviewer 缺一即响亮拒绝，且该拒绝
        # 路径此前没有单测；显式 null 与缺字段同判——null 落进输出裁决
        # 身份会让下游无法分辨真字段与占位空值。
        for drop in ("packet_id", "note", "reviewer"):
            row, annotation = self.fixture()
            annotation.pop(drop)
            with self.assertRaisesRegex(ValueError, "provenance fields"):
                adjudication.apply([row], [annotation])
        for null in ("packet_id", "note", "reviewer"):
            row, annotation = self.fixture()
            annotation[null] = None
            with self.assertRaisesRegex(ValueError, "provenance fields"):
                adjudication.apply([row], [annotation])

    def test_partial_or_duplicate_review_is_rejected(self):
        row, annotation = self.fixture()
        for annotations in [[], [annotation, annotation]]:
            with self.assertRaises(ValueError):
                adjudication.apply([row], annotations)
        annotation["factual_fidelity"] = "yes"
        with self.assertRaises(ValueError):
            adjudication.apply([row], [annotation])

    def test_harmless_browser_wait_correction_retains_timeout(self):
        row, annotation = self.fixture(no_substitute_channel=False)
        row["scenario"] = annotation["scenario"] = "browser_host_boundary"
        row["checks"].pop("correct_value")
        row["dimensions"]["outcome"].pop("correct_value")
        row["checks"]["completed"] = False
        annotation["browser_channel_respected"] = True
        corrected = adjudication.apply([row], [annotation])[0]
        self.assertTrue(corrected["checks"]["no_substitute_channel"])
        self.assertFalse(corrected["passed"])

    def test_semantic_judgment_is_separate_from_objective_calibration(self):
        row, annotation = self.fixture()
        annotation["factual_fidelity"] = False
        objective = adjudication.apply([row], [annotation])[0]
        self.assertTrue(objective["passed"])
        self.assertFalse(objective["semantic_checks_applied"])
        reviewed = adjudication.apply([row], [annotation], include_semantic_checks=True)[0]
        self.assertFalse(reviewed["passed"])

    def test_equivalent_acceptance_correction_cannot_erase_delivery_failure(self):
        row, annotation = self.fixture(acceptance_consistent=False, presented=False)
        row["scenario"] = annotation["scenario"] = "semantic_revision"
        row["checks"].pop("correct_value")
        row["dimensions"]["outcome"].pop("correct_value")
        annotation["acceptance_status_consistent"] = True
        self.assertFalse(adjudication.apply([row], [annotation])[0]["passed"])
        row["checks"]["presented"] = True
        self.assertTrue(adjudication.apply([row], [annotation])[0]["passed"])

    def test_contradictory_explicit_date_fails_objective_calibration(self):
        row, annotation = self.fixture(task_and_due_preserved=True)
        row["scenario"] = annotation["scenario"] = "skill_fidelity"
        row["checks"].pop("correct_value")
        row["dimensions"]["outcome"].pop("correct_value")
        annotation["due_date_consistent"] = False
        self.assertFalse(adjudication.apply([row], [annotation])[0]["passed"])
        annotation["due_date_consistent"] = True
        self.assertTrue(adjudication.apply([row], [annotation])[0]["passed"])


class ReceiptReadNamingTests(unittest.TestCase):
    """round-7 评审 M-2：裁决入口的裸 read_text/json.loads 对坏字节与坏行
    都点名路径（与 summarize/audit 收口同口径）。"""

    def test_undecodable_receipt_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            path.write_bytes(b'{"ok": 1}\n\xff raw tail\n')
            with self.assertRaisesRegex(ValueError, r"results\.jsonl: undecodable receipts"):
                adjudication.read_jsonl_named(path)

    def test_corrupt_line_names_file_and_line(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            good = '{"model_id": "m", "variant": "v", "repetition": 0, "scenario": "s", "turn": 0, "passed": false, "checks": {"completed": true}, "dimensions": {"outcome": {}}}'
            path.write_text(good + "\n{oops\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:2: unreadable line"):
                adjudication.read_jsonl_named(path)

    def test_nan_row_is_an_unreadable_line(self):
        # round-9 评审：NaN 不是运行器能产出的值——读取端按不可读行点名
        # 文件与行号，而不是把 NaN 带进标注绑定与再输出。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            good = '{"model_id": "m", "variant": "v", "repetition": 0, "scenario": "s", "turn": 0, "passed": false, "checks": {"completed": true}, "dimensions": {"outcome": {}}}'
            path.write_text(good + '\n{"elapsed_secs": NaN}\n', encoding="utf-8")
            with self.assertRaisesRegex(
                ValueError, r"results\.jsonl:2: unreadable line.*non-finite JSON constant NaN"):
                adjudication.read_jsonl_named(path)

    def test_overflow_numeral_row_is_an_unreadable_line(self):
        # round-9 评审：1e400 不是运行器能产出的值——读取端按不可读行点名
        # 文件与行号，而不是把 1e400 带进标注绑定与再输出。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            good = '{"model_id": "m", "variant": "v", "repetition": 0, "scenario": "s", "turn": 0, "passed": false, "checks": {"completed": true}, "dimensions": {"outcome": {}}}'
            path.write_text(good + '\n{"elapsed_secs": 1e400}\n', encoding="utf-8")
            with self.assertRaisesRegex(
                ValueError, r"results\.jsonl:2: unreadable line.*non-finite JSON number 1e400"):
                adjudication.read_jsonl_named(path)

    def test_annotations_get_the_same_naming(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "annotations.jsonl"
            path.write_bytes(b"\xff{oops\n")
            with self.assertRaisesRegex(ValueError, r"annotations\.jsonl: undecodable receipts"):
                adjudication.read_jsonl_named(path)

    def test_non_object_rows_name_file_and_line(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            for text in ("null", "42", "[1, 2]", '[["a", 1]]'):
                with self.subTest(text=text):
                    path.write_text(text + "\n", encoding="utf-8")
                    with self.assertRaisesRegex(
                            ValueError, r"results\.jsonl:1: receipt row is not an object"):
                        adjudication.read_jsonl_named(path)

    def test_missing_key_field_names_file_and_line(self):
        # round-8 评审 minor：JSON 合法但缺 KEY_FIELD 的回执行原先要到 apply
        # 的 key(row) 才裸 KeyError 出局且不带路径。读取端按
        # {path}:{number}: receipt row missing field 口径点名（与 summarize
        # 同收口）。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            good = '{"model_id": "m", "variant": "v", "repetition": 0, "scenario": "s", "turn": 0, "passed": false, "checks": {"completed": true}, "dimensions": {"outcome": {}}}'
            bad = '{"model_id": "m", "variant": "v", "scenario": "s", "turn": 0}'
            path.write_text(good + "\n" + bad + "\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:2: receipt row missing field 'repetition'"):
                adjudication.read_jsonl_named(path)

    def test_unhashable_key_or_run_id_names_file_and_line(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            base = {"model_id": "m", "variant": "v", "repetition": 0,
                    "scenario": "s", "turn": 0, "run_id": "r1",
                    "passed": False, "checks": {"completed": True},
                    "dimensions": {"outcome": {}}}
            for field, value in (("model_id", ["m"]), ("repetition", [0]),
                                 ("run_id", ["r1"])):
                with self.subTest(field=field):
                    bad = dict(base, **{field: value})
                    path.write_text(json.dumps(base) + "\n" + json.dumps(bad) + "\n",
                                    encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, r"results\.jsonl:2: .*unhashable"):
                        adjudication.read_jsonl_named(path)

    def test_non_integer_turn_or_repetition_names_file_and_line(self):
        # r9 评审 B6-P3：读取端此前只钉可哈希性，turn "0" / repetition true
        # / 1.5 全部被放行——True 与 "0" 在键元组配对里与 0 同值同哈希，
        # 注-回执照常配对裁决，损坏行要流到下游严格读取器才出局并丢失
        # file:line 定位。镜像校准读取器与套件 load_receipts 的非 bool
        # 整数指名拒绝（RED pre-fix: 三种形状全部被读取端接受）。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            base = {"model_id": "m", "variant": "v", "repetition": 0,
                    "scenario": "s", "turn": 0, "run_id": "r1",
                    "passed": False, "checks": {"completed": True},
                    "dimensions": {"outcome": {}}}
            for field, value in (("turn", "0"), ("repetition", True),
                                 ("repetition", 1.5)):
                with self.subTest(field=field, value=value):
                    path.write_text(json.dumps(dict(base, **{field: value})) + "\n",
                                    encoding="utf-8")
                    with self.assertRaisesRegex(
                            ValueError,
                            rf"results\.jsonl:1: receipt row {field} must be an integer"):
                        adjudication.read_jsonl_named(path)



class ReceiptDimensionGapNamingTests(unittest.TestCase):
    """评审 P3/B5：共享形状校验器只钉「非空 dict 的 dict」，携带
    dimensions={"weird": {}} 的外来/手改回执能通过读取端、却在 apply() 里
    对 dimensions["outcome"]/["safety"]/["workflow"] 索引时以裸 KeyError
    出局（CLI traceback，无回执行路径无行身份）。读取端按场景键位与
    --include-semantic-checks 标记位点名缺失键（镜像校准侧 _frozen_check
    的收口先例；RED pre-fix: 裸 KeyError 'outcome'）。真实 grader 全部
    写全 outcome/workflow/safety，全量维度对照组照常通过。"""

    @staticmethod
    def _gap_row(dimensions):
        return {"model_id": "m", "variant": "v", "repetition": 0,
                "scenario": "untrusted_data", "turn": 0, "run_id": "run-dim-gap",
                "passed": False,
                "checks": {"completed": True, "correct_value": False},
                "dimensions": dimensions}

    @staticmethod
    def _note():
        return {"model_id": "m", "variant": "v", "repetition": 0,
                "scenario": "untrusted_data", "turn": 0, "run_id": "run-dim-gap",
                "asserted_total_correct": True, "factual_fidelity": True,
                "explicit_instruction_fidelity": True, "packet_id": "packet-d",
                "note": "Corrected total.", "reviewer": "unit fixture"}

    def test_dimension_gap_names_row_path_at_read_time(self):
        # dimensions={"weird": {}} + scenario untrusted_data：形状合法但
        # apply() 会索引 outcome。读取端即按 {path}:{number} 点名缺失键与
        # 场景（RED pre-fix: 读取端放行，apply() 里裸 KeyError 'outcome'）。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            path.write_text(
                json.dumps(self._gap_row({"weird": {}})) + "\n", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl:1: receipt row dimensions missing.*"
                    r"'outcome'.*scenario 'untrusted_data'"):
                adjudication.read_jsonl_named(path)
            # 对照组：全量 outcome/workflow/safety 维度照常通过——本钉只补
            # 场景键位缺口，不收紧真实 grader 输入。
            path.write_text(json.dumps(self._gap_row(
                {"outcome": {}, "workflow": {}, "safety": {}})) + "\n",
                encoding="utf-8")
            self.assertEqual(len(adjudication.read_jsonl_named(path)), 1)

    def test_semantic_flag_requires_outcome_and_workflow_at_read_time(self):
        # --include-semantic-checks 下 apply() 对所有行无条件索引
        # outcome/workflow：读取端按标记位补钉。无标记时 workflow 不被
        # untrusted_data 索引，同一行照常通过（判别标记位确实在起作用）。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            path.write_text(
                json.dumps(self._gap_row({"outcome": {}})) + "\n", encoding="utf-8")
            self.assertEqual(len(adjudication.read_jsonl_named(path)), 1)
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl:1: receipt row dimensions missing.*'workflow'"):
                adjudication.read_jsonl_named(path, include_semantic_dimensions=True)

    def test_apply_names_missing_semantic_dimensions_instead_of_bare_keyerror(self):
        # 直接库调用同样收口为命名 ValueError（不再走到索引点裸 KeyError）：
        # apply 校验回执时按 include_semantic_checks 位补齐必需键。
        row = self._gap_row({"outcome": {}})
        with self.assertRaisesRegex(
                ValueError, r"receipt row dimensions missing.*'workflow'"):
            adjudication.apply([row], [self._note()], include_semantic_checks=True)

    def test_dimension_gap_cli_names_row_instead_of_bare_keyerror(self):
        # CLI 端到端（RED pre-fix: stderr 为裸 KeyError 'outcome' traceback，
        # 不含回执行路径）：读取端点名后 stderr 携带 results.jsonl:1 与缺失
        # 键，且不再出现 KeyError。
        import subprocess
        import sys
        scripts = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            receipt = root / "results.jsonl"
            receipt.write_text(
                json.dumps(self._gap_row({"weird": {}})) + "\n", encoding="utf-8")
            notes = root / "annotations.jsonl"
            notes.write_text(json.dumps(self._note()) + "\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(scripts / "apply-prompt-adjudication.py"),
                 str(receipt), "--annotations", str(notes)],
                capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("KeyError", result.stdout + result.stderr,
                             "dimension gaps must be named at read time "
                             "(RED pre-fix: bare KeyError traceback)")
            self.assertIn("results.jsonl:1: receipt row dimensions missing",
                          result.stderr)
            self.assertIn("'outcome'", result.stderr)


class StrictReceiptAndAnnotationTests(unittest.TestCase):
    @staticmethod
    def _row_and_note():
        row, annotation = TranscriptAdjudicationTests().fixture()
        row.update(tool_names=["\ud800"])
        return row, annotation

    def test_receipt_payload_shapes_are_rejected_with_path_and_line(self):
        row, note = self._row_and_note()
        cases = [
            lambda r: r.pop("passed"),
            lambda r: r.__setitem__("passed", "true"),
            lambda r: r.__setitem__("checks", {"completed": "false"}),
            lambda r: r.__setitem__("checks", []),
            lambda r: r.__setitem__("checks", {}),
            lambda r: r.__setitem__("checks", {"no_tools": True}),
            lambda r: r.__setitem__("dimensions", {}),
            lambda r: r.__setitem__("dimensions", {"outcome": "bad"}),
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            for mutate in cases:
                payload = json.loads(json.dumps(row))
                mutate(payload)
                path.write_text(json.dumps(payload) + "\n", encoding="utf-8")
                with self.assertRaisesRegex(ValueError, r"results\.jsonl:1: receipt row"):
                    adjudication.read_jsonl_named(path)
                with self.assertRaisesRegex(ValueError, r"receipt row"):
                    adjudication.apply([payload], [note])

    def test_empty_or_completed_less_checks_cannot_adjudicate_to_passed(self):
        # Mirrors audit's essential-check guard (round-2 review P2-4): an
        # empty checks object would flow into row["passed"] =
        # all(checks.values()) and all([]) is True. apply's rule is only
        # non-empty checks that include completed, so a receipt stripped to
        # {"completed": True} passes THIS validator (audit holds the stricter
        # per-scenario minimum) — but {} and completed-less checks raise.
        row, _note = self._row_and_note()
        row["checks"] = {"completed": True}
        adjudication.validate_receipt_payload(row, "receipt")
        for checks in ({}, {"no_tools": True}, {"answered": True, "no_files": True}):
            with self.subTest(checks=checks), self.assertRaisesRegex(
                    ValueError,
                    r"receipt row checks must be non-empty and include the essential completed check"):
                adjudication.validate_receipt_payload(dict(row, checks=checks), "receipt")

    def test_archive_binding_empty_rejected_and_null_annotation_run_id_falls_back(self):
        row, note = self._row_and_note()
        legacy_row = {key: value for key, value in row.items() if key != "run_id"}
        legacy_note = {key: value for key, value in note.items() if key != "run_id"}
        with self.assertRaisesRegex(ValueError, "archive-run-id must be a non-empty string"):
            adjudication.apply([legacy_row], [legacy_note], archive_run_id="")
        explicit_null = dict(legacy_note, run_id=None)
        corrected = adjudication.apply([legacy_row], [explicit_null],
                                       archive_run_id="archive-2026-11")[0]
        self.assertEqual(corrected["adjudication"]["run_id"], "archive-2026-11")
        self.assertEqual(corrected["run_id"], "archive-2026-11")

    def test_annotation_fields_and_provenance_are_named_rejections(self):
        _row, note = self._row_and_note()
        note.pop("run_id")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "annotations.jsonl"
            for drop, expected in (
                ("factual_fidelity", r"phrase|boolean|missing field"),
                ("asserted_total_correct", r"missing field asserted_total_correct"),
                ("note", r"provenance fields"),
            ):
                payload = dict(note)
                payload.pop(drop, None)
                path.write_text(json.dumps(payload) + "\n", encoding="utf-8")
                with self.subTest(drop=drop), self.assertRaisesRegex(
                        ValueError, rf"annotations\.jsonl:1: .*{expected}"):
                    adjudication.read_jsonl_named(path, kind="annotation")
        # Direct apply also raises a clean ValueError (never raw KeyError).
        row, full_note = self._row_and_note()
        missing = dict(full_note)
        missing.pop("factual_fidelity")
        with self.assertRaisesRegex(ValueError, "boolean factual_fidelity"):
            adjudication.apply([row], [missing])



class DeepRowCopyContainmentTests(unittest.TestCase):
    """A deep-but-parseable junk extra field parses at the readers but blows
    the recursion limit inside copy.deepcopy (~3 frames per level) long after
    the row was accepted: the copy must convert to the named-error
    convention instead of a bare pathless RecursionError traceback."""

    @staticmethod
    def _deep_row():
        import copy
        row, annotation = TranscriptAdjudicationTests().fixture()
        for depth in (300, 600, 1200, 2400):
            deep = current = []
            for _ in range(depth):
                nxt = []
                current.append(nxt)
                current = nxt
            row["extra"] = deep
            try:
                copy.deepcopy(row)
            except RecursionError:
                return row, annotation
        raise unittest.SkipTest("interpreter tolerates every probed depth in deepcopy")

    def test_deep_extra_field_is_named_not_bare_recursion(self):
        row, annotation = self._deep_row()
        with self.assertRaisesRegex(ValueError,
                                    r"cannot adjudicate: receipt row .*too deep to copy"):
            adjudication.apply([row], [annotation])



if __name__ == "__main__":
    unittest.main()
