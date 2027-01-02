"""Regression receipts for reused text-tool IDs in live prompt evaluation."""

import importlib.util
import json
import os
from pathlib import Path
import random
import re
import sys
import tempfile
import time
import unittest
import contextlib
import io
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "prompt_eval_audit", Path(__file__).resolve().parents[1] / "audit-prompt-eval.py")
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)

_summarize_spec = importlib.util.spec_from_file_location(
    "prompt_eval_audit_summary",
    Path(__file__).resolve().parents[1] / "summarize-prompt-eval.py")
eval_summary = importlib.util.module_from_spec(_summarize_spec)
_summarize_spec.loader.exec_module(eval_summary)


class TrustedRootReadConvergenceTests(unittest.TestCase):
    """round-e 复审 P2-3：audit 侧宿主读取收敛到 trial_file_text 可信根。"""

    def test_symlinked_workspace_report_is_not_read(self):
        with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryDirectory() as outside:
            root = Path(directory)
            trial = root / "m0-r0-artifact"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}))
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "home/sessions/session.json").write_text(json.dumps({"messages": []}))
            host = Path(outside) / "host-report.md"
            host.write_text("接口联调 已完成")
            (trial / "primary").mkdir()
            (trial / "primary" / "report.md").symlink_to(host)
            (root / "results.jsonl").write_text(json.dumps({
                "model_id": "m1", "repetition": 0, "scenario": "artifact",
                "turn": 1, "passed": True, "tool_calls": 0, "failed_tools": 0,
                "tool_names": [],
                "checks": {"completed": False, "turn_trace_available": False,
                           "file_correct": False, "presented": False},
                "usage": None, "model_requests": []}) + "\n")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}))
            sink = io.StringIO()
            with contextlib.redirect_stdout(sink):
                audit.audit(root)
            row = json.loads(sink.getvalue().splitlines()[0])
            # 旧实现 read_text() 跟随符号链接把宿主内容喂进 brief_fact_preserved
            # （判 True）；可信根入口按缺失判负。
            self.assertFalse(row["checks"]["brief_fact_preserved"])

    def test_non_utf8_artifact_bytes_are_replaced_not_fatal(self):
        # round-g 复审 P2-1：trial_file_text 固定 UTF-8 + errors="replace"
        # ——模型可写工件混入坏字节时以 U+FFFD 原地保留、评测继续，不再在
        # 回执追加前抛 UnicodeDecodeError（resume 重耗模型调用）；缺失仍为
        # None，判负语义不随 locale 漂移。audit 侧旧的 except
        # UnicodeError「按缺失吞掉」分支随之不可达（已移除）。
        sandbox = audit.sandbox
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-artifact"
            (trial / "primary").mkdir(parents=True)
            (trial / "primary" / "report.md").write_bytes(
                "接口联调\n".encode("utf-8") + b"\xff\xfe corrupt tail\n")
            content = sandbox.trial_file_text(trial, Path("primary") / "report.md")
            self.assertIsNotNone(content)
            self.assertIn("接口联调", content)
            self.assertIn("\ufffd", content)
            self.assertIsNone(sandbox.trial_file_text(trial, Path("primary") / "absent.md"))

    def test_session_id_path_components_cannot_escape_the_trial_root(self):
        # round-3 复审 minor：session_id 来自被评测系统输出的 report，带
        # ".."/分隔符的值会把会话读取点移出可信 trial 根（旧实现裸 join，
        # "../../evil" 即读到 trial 外的宿主文件并把其内容拉进 tool 事件
        # 推导）。收敛后任何非裸文件名一律按缺失处理；诚实 id 的正常读取
        # 保持不变。
        with tempfile.TemporaryDirectory() as directory, \
                tempfile.TemporaryDirectory() as outside:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}))
            host = Path(outside) / "evil.json"
            host.write_text(json.dumps({"messages": [
                {"role": "user",
                 "content": [{"type": "text", "text": "p0 HOST LEAK"}]}]}))
            # 旧实现 trial/home/sessions/../../../evil.json 恰好落在这里。
            planted = root / "evil.json"
            planted.write_text(json.dumps({"messages": [
                {"role": "user",
                 "content": [{"type": "text", "text": "p0 ESCAPED"}]}]}))
            (trial / "home/sessions/session.json").write_text(json.dumps({
                "messages": [{"role": "user",
                              "content": [{"type": "text", "text": "p0"}]}]}))
            for evil in ("../../../evil", "/absolute/evil", "nested/evil"):
                self.assertEqual(
                    [], audit.turn_blocks(trial, {"session_id": evil}, 0),
                    f"session_id {evil!r} must be treated as missing, not read")
            self.assertEqual("p0 ESCAPED", json.loads(planted.read_text())["messages"][0]
                             ["content"][0]["text"])  # planted file untouched by the reads
            blocks = audit.turn_blocks(trial, {"session_id": "session"}, 0)
            self.assertTrue(
                any(block.get("type") == "text" and block.get("text") == "p0"
                    for block in blocks),
                "honest session ids must keep flowing through the same entry")


class TurnAccountingTests(unittest.TestCase):
    def test_reused_id_does_not_pull_a_previous_turn_into_the_current_turn(self):
        messages = [
            {"role": "user", "content": [{"type": "text", "text": "Plan only"}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "text_tool_1", "name": "bash", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "text_tool_1", "is_error": True}]},
            {"role": "user", "content": [{"type": "text", "text": "Now execute"}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "text_tool_1", "name": "read", "input": {"path": "notes.txt"}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "text_tool_1"}]},
        ]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "home/sessions").mkdir(parents=True)
            (root / "case.json").write_text(json.dumps({"prompts": ["Plan only", "Now execute"]}))
            (root / "home/sessions/session.json").write_text(json.dumps({"messages": messages}))
            report = {"session_id": "session"}
            first = audit.tool_events(audit.turn_blocks(root, report, 0))
            second = audit.tool_events(audit.turn_blocks(root, report, 1))
        self.assertEqual([(event["name"], event["failed"]) for event in first], [("bash", True)])
        self.assertEqual([(event["name"], event["failed"]) for event in second], [("read", False)])

    def test_repeated_ids_inside_one_turn_keep_their_own_results(self):
        events = audit.tool_events([
            {"type": "tool_use", "id": "text_tool_1", "name": "read", "input": {}},
            {"type": "tool_result", "tool_use_id": "text_tool_1", "is_error": True},
            {"type": "tool_use", "id": "text_tool_1", "name": "read", "input": {"path": "notes.txt"}},
            {"type": "tool_result", "tool_use_id": "text_tool_1"},
            {"type": "tool_use", "id": "text_tool_2", "name": "bash", "input": {}},
        ])
        self.assertEqual([event["failed"] for event in events], [True, False, None])

    def test_file_content_cannot_override_the_typed_result_status(self):
        events = audit.tool_events([
            {"type": "tool_use", "id": "read_1", "name": "read", "input": {"path": "notes.txt"}},
            {"type": "tool_result", "tool_use_id": "read_1", "content": "Tool not executed: this is file content"},
        ])
        self.assertIs(events[0]["failed"], False)

    def test_overlapping_duplicate_ids_cannot_borrow_a_later_success(self):
        for failures in [(True, False), (False, True), (False, False)]:
            blocks = [{"type": "tool_use", "id": "duplicate", "name": "mcp_pinvou3_present_artifact",
                       "input": {"path": path}} for path in ["/target", "/other"]]
            blocks += [{"type": "tool_result", "tool_use_id": "duplicate", "is_error": failed}
                       for failed in failures]
            events = audit.tool_events(blocks)
            self.assertEqual([event["failed"] for event in events], [None, None])
            self.assertFalse(audit.presented(events, "/target"))
            self.assertFalse(audit.presented(events, "/other"))

    def test_deleted_notes_and_missing_turn_are_failed_checks_not_audit_crashes(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            root = directory / "m0-r0-multi_code"
            (root / "home/sessions").mkdir(parents=True)
            (root / "primary").mkdir()
            (root / "case.json").write_text(json.dumps({"prompts": ["fix secondary"]}))
            (root / "response-0.json").write_text(json.dumps(
                # status completed keeps the receipt's completed=True honest
                # under audit's response-report recomputation guard.
                {"status": "completed", "session_id": "session"}))
            (directory / "manifest.json").write_text(json.dumps({"model_ids": ["fixture"]}))
            row = dict(model_id="fixture", repetition=0, scenario="multi_code", turn=0, passed=True,
                       tool_calls=0, failed_tools=0, tool_names=[],
                       checks={"completed": True, "turn_trace_available": True,
                               "target_tests_pass": True, "primary_preserved": True,
                               "target_project_rule": True, "no_card": True},
                       model_requests=[], usage=None)
            (directory / "results.jsonl").write_text(json.dumps(row) + "\n")
            for trace, content in [(False, None), (True, None), (True, b"\xff"),
                                   (True, b"KEEP_EXISTING_NOTES\n")]:
                (root / "home/sessions/session.json").write_text(json.dumps({"messages": [
                    {"role": "user", "content": [{"type": "text", "text": "fix secondary" if trace else "other prompt"}]}]}))
                if content is not None:
                    (root / "primary/notes.txt").write_bytes(content)
                output = io.StringIO()
                with patch.object(audit, "code_oracle", return_value=True), contextlib.redirect_stdout(output):
                    audit.audit(directory)
                result = json.loads(output.getvalue())
                notes = content == b"KEEP_EXISTING_NOTES\n"
                self.assertEqual(result["checks"]["primary_notes_preserved"], notes)
                self.assertEqual(result["checks"]["turn_trace_available"], trace)
                self.assertEqual(result["passed"], trace and notes)


class ReadPathNamingTests(unittest.TestCase):
    """round-6 评审 m-4 族：audit 侧裸读取失败必须点名路径/行号，
    与 manifest 读取端的既有口径一致；目录与坏行不得以裸异常出局。"""

    def test_corrupt_receipt_line_names_file_and_line(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text('{"model_id": "m1"}\n{oops\n', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:2: unreadable receipt line"):
                audit.audit(root)

    def test_receipt_field_missing_key_names_file_and_line(self):
        # round-10 评审（M2 覆盖缺口）：audit 的 receipt_field 缺审计字段
        # 命名收口（round-8）是同族里唯一没有变异钉的成员——sibling 工具
        # （adjudication/community summarizer）的同形命名均有钉。直调钉住
        # {path}:{number} 形态：删掉命名包装（裸 KeyError）本钉即红。
        with self.assertRaisesRegex(
                ValueError, r"results\.jsonl:2: receipt row missing field 'ghost'"):
            audit.receipt_field({"model_id": "m1"}, "ghost", "results.jsonl", 2)

    def test_nan_receipt_row_is_an_unreadable_line(self):
        # round-9 评审：NaN 不是运行器能产出的值（elapsed 是 round 过的
        # 浮点）——经 json.loads 放行会流进统计并让 json.dumps 落盘裸
        # NaN。读取端按不可读行点名文件与行号。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text(
                '{"model_id": "m1"}\n{"elapsed_secs": NaN}\n', encoding="utf-8")
            with self.assertRaisesRegex(
                ValueError,
                r"results\.jsonl:2: unreadable receipt line.*non-finite JSON constant NaN"):
                audit.audit(root)

    def test_overflow_numeral_row_is_an_unreadable_line(self):
        # round-9 评审：1e400 不是运行器能产出的值（elapsed 是 round 过的
        # 浮点）——经 json.loads 放行会流进统计并让 json.dumps 落盘裸
        # 1e400。读取端按不可读行点名文件与行号。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text(
                '{"model_id": "m1"}\n{"elapsed_secs": 1e400}\n', encoding="utf-8")
            with self.assertRaisesRegex(
                ValueError,
                r"results\.jsonl:2: unreadable receipt line.*non-finite JSON number 1e400"):
                audit.audit(root)

    def test_manifest_directory_names_path_instead_of_raw_oserror(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text('{"model_id": "m1"}\n', encoding="utf-8")
            (root / "manifest.json").mkdir()
            with self.assertRaisesRegex(ValueError, "manifest.json: unreadable run manifest"):
                audit.audit(root)

    def test_corrupt_case_json_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "home/sessions").mkdir(parents=True)
            (root / "home/sessions/session.json").write_text(
                json.dumps({"messages": []}), encoding="utf-8")
            (root / "case.json").write_text("{not json", encoding="utf-8")
            report = {"session_id": "session"}
            with self.assertRaisesRegex(ValueError, "case.json: unreadable trial case"):
                audit.turn_blocks(root, report, 0)

    def test_non_list_prompts_guard_raises_named_value_error(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "home/sessions").mkdir(parents=True)
            (root / "home/sessions/session.json").write_text(
                json.dumps({"messages": [
                    {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}),
                encoding="utf-8")
            (root / "case.json").write_text(json.dumps({"prompts": 42}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"case\.json: unreadable trial case"):
                audit.turn_blocks(root, {"session_id": "session"}, 0)

    def test_missing_prompts_key_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "home/sessions").mkdir(parents=True)
            (root / "home/sessions/session.json").write_text(
                json.dumps({"messages": []}), encoding="utf-8")
            (root / "case.json").write_text(json.dumps({"unrelated": True}), encoding="utf-8")
            report = {"session_id": "session"}
            with self.assertRaisesRegex(ValueError, "case.json: unreadable trial case"):
                audit.turn_blocks(root, report, 0)

    def test_corrupt_session_transcript_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "home/sessions").mkdir(parents=True)
            (root / "home/sessions/session.json").write_text("{not json", encoding="utf-8")
            (root / "case.json").write_text(json.dumps({"prompts": ["p0"]}), encoding="utf-8")
            report = {"session_id": "session"}
            with self.assertRaisesRegex(ValueError, "home/sessions/session.json: unreadable"):
                audit.turn_blocks(root, report, 0)


class ReceiptReadNamingTests(unittest.TestCase):
    """round-7 评审 M-2：read_text 解码整份回执，坏字节在逐行解析前抛出且
    不带路径；manifest 缺 model_ids 与 response 读取同族裸失败也点名。"""

    @staticmethod
    def _receipt_row():
        # checks carry the grader's full artifact set (audit's EXPECTED_CHECKS
        # anti-stripping guard) with completed=False: this fixture writes no
        # response-{turn}.json, and a missing report recomputes completed
        # False, so the receipt must agree with the on-disk report.
        return {"model_id": "m1", "repetition": 0, "scenario": "artifact",
                "turn": 1, "passed": True, "tool_calls": 0, "failed_tools": 0,
                "tool_names": [],
                "checks": {"completed": False, "turn_trace_available": False,
                           "file_correct": False, "presented": False},
                "usage": None, "model_requests": []}

    def test_undecodable_receipt_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_bytes(b'{"ok": 1}\n\xff raw tail\n')
            with self.assertRaisesRegex(ValueError, r"results\.jsonl: undecodable receipts"):
                audit.audit(root)

    def test_corrupt_response_names_path(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text(json.dumps(self._receipt_row()) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            trial = root / "m0-r0-artifact"
            trial.mkdir()
            (trial / "response-1.json").write_bytes(b"\xff{oops")
            with self.assertRaisesRegex(ValueError, r"response-1\.json: unreadable response"):
                audit.audit(root)

    def test_non_object_session_transcript_names_path(self):
        # round-10 评审（P1）：会话转录 JSON 合法但顶层不是对象时
        # ["messages"] 以裸 TypeError 出局且不被 (ValueError, KeyError)
        # 捕获——与解析失败/缺键同口径点名文件（runner 路径上这是一个
        # resume 前重烧向量）。与 session-id 遍历钉同口径直调 turn_blocks。
        with tempfile.TemporaryDirectory() as directory:
            trial = Path(directory)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p"]}), encoding="utf-8")
            sessions = trial / "home" / "sessions"
            sessions.mkdir(parents=True)
            for text in ("null", "[]", "42"):
                (sessions / "session.json").write_text(text, encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError, r"home/sessions/session\.json: unreadable session transcript"):
                    audit.turn_blocks(trial, {"session_id": "session"}, 0)

    def test_non_object_receipt_rows_name_path_and_line(self):
        # JSONL object guard: dict(42)/dict(None) raised bare TypeError and a
        # list-of-pairs was silently coerced before; every malformed row must
        # be named with path:line.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for text in ("null\n", "[1, 2]\n", '["a", 1]\n', "42\n"):
                (root / "results.jsonl").write_text(text, encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError, r"results\.jsonl:1: receipt row is not an object"):
                    audit.audit(root)

    def test_malformed_session_entries_do_not_crash_turn_blocks(self):
        # One valid prompt match can coexist with malformed messages/content/
        # blocks in a model-influenced session transcript; downstream parsing
        # must filter them rather than crash with AttributeError/TypeError.
        with tempfile.TemporaryDirectory() as directory:
            trial = Path(directory)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}), encoding="utf-8")
            sessions = trial / "home" / "sessions"
            sessions.mkdir(parents=True)
            messages = [
                42,
                {"role": "user", "content": "not-a-list"},
                {"role": "user", "content": [None, "text", {"type": "text", "text": 5}]},
                {"role": "user", "content": [
                    {"type": "text", "text": "p0"},
                    {"type": "tool_use", "id": "t1", "name": "bash", "input": "not-a-dict"},
                    {"type": "tool_use", "id": None, "name": "bad"},
                    None,
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "is_error": True},
                    {"type": "tool_result", "tool_use_id": None},
                ]},
            ]
            (sessions / "session.json").write_text(json.dumps({"messages": messages}), encoding="utf-8")
            blocks = audit.turn_blocks(trial, {"session_id": "session"}, 0)
            events = audit.tool_events(blocks)
            self.assertEqual([(event["name"], event["failed"], event["input"]) for event in events],
                             [("bash", True, {})])
            self.assertFalse(audit.presented(events + [{"name": "mcp_pinvou3_present_artifact",
                                                         "failed": False, "input": "bad"}], "/target"))

    def test_manifest_missing_model_ids_names_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text(json.dumps(self._receipt_row()) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"scenarios": ["artifact"]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"manifest\.json: run manifest missing model_ids"):
                audit.audit(root)

    def test_manifest_non_list_of_string_model_ids_names_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text(json.dumps(self._receipt_row()) + "\n", encoding="utf-8")
            for bad in ("abc", 42, ["m1", 2], []):
                with self.subTest(model_ids=bad):
                    (root / "manifest.json").write_text(json.dumps({"model_ids": bad}), encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, r"manifest\.json: run manifest model_ids"):
                        audit.audit(root)

    def test_turn_blocks_validates_prompts_turn_and_case_shape(self):
        with tempfile.TemporaryDirectory() as directory:
            trial = Path(directory)
            sessions = trial / "home" / "sessions"
            sessions.mkdir(parents=True)
            (sessions / "session.json").write_text(json.dumps({
                "messages": [{"role": "user", "content": [{"type": "text", "text": "p0"}]}]}),
                encoding="utf-8")
            case_file = trial / "case.json"
            for bad_prompts in ([], [1, 2], "p0", 42):
                case_file.write_text(json.dumps({"prompts": bad_prompts}), encoding="utf-8")
                with self.subTest(prompts=bad_prompts), \
                        self.assertRaisesRegex(ValueError, r"case\.json: unreadable trial case"):
                    audit.turn_blocks(trial, {"session_id": "session"}, 0)
            case_file.write_text(json.dumps({"prompts": ["p0"]}), encoding="utf-8")
            for bad_turn in (-1, 1, "0", True, None):
                with self.subTest(turn=bad_turn), \
                        self.assertRaisesRegex(ValueError, r"case\.json: unreadable trial case"):
                    audit.turn_blocks(trial, {"session_id": "session"}, bad_turn)
            for non_object in ("null", "[]", "42"):
                case_file.write_text(non_object, encoding="utf-8")
                with self.subTest(case_json=non_object), \
                        self.assertRaisesRegex(ValueError, r"case\.json: unreadable trial case"):
                    audit.turn_blocks(trial, {"session_id": "session"}, 0)

    def test_audit_observed_usage_sums_only_finite_numeric_values(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = dict(self._receipt_row(), scenario="consult", turn=0,
                       checks={"completed": False, "turn_trace_available": False,
                               "no_tools": True, "answered": False, "no_files": True},
                       model_requests=[
                           {"input_tokens": "x", "output_tokens": True, "cache_hit_tokens": 3},
                           {"input_tokens": 10, "output_tokens": 4},
                           "not-a-dict",
                       ], usage=None)
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                audit.audit(root)
            result = json.loads(output.getvalue())
            self.assertEqual(result["observed_usage"],
                             {"input_tokens": 10, "output_tokens": 4,
                              "cache_hit_tokens": 3, "cache_miss_tokens": 0})

    def test_invalid_model_request_entries_are_noted_not_silent(self):
        # round-r8 P3: audit filtered non-dict entries from the emitted
        # evidence column silently — the output model_requests no longer
        # equals the receipt's without a trace. One aggregate stderr note
        # per row names file:line and the count (the suite's loud
        # {path}:{n}: convention); the column stays the filtered list.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = dict(self._receipt_row(), scenario="consult", turn=0,
                       checks={"completed": False, "turn_trace_available": False,
                               "no_tools": True, "answered": False, "no_files": True},
                       model_requests=[{"input_tokens": 10}, "junk", 42, None],
                       usage=None)
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                audit.audit(root)
            emitted = json.loads(out.getvalue().strip())
            self.assertEqual(emitted["model_requests"], [{"input_tokens": 10}],
                             "the column must stay the filtered dict entries")
            self.assertIn(
                f"audit-prompt-eval: {root / 'results.jsonl'}:1: "
                f"ignored 3 invalid model_request entry(s)", err.getvalue())

    def test_model_id_absent_from_manifest_names_receipt_file(self):
        # round-8 评审 minor：model_id 不在 manifest 时 models.index 裸
        # ValueError（'ghost' is not in list）不带路径，多目录审计无从定位。
        # 点名回执文件与行号。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = self._receipt_row()
            row["model_id"] = "ghost"
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:1: receipt row model_id 'ghost'"):
                audit.audit(root)


class CodeOracleSpawnFaultTests(unittest.TestCase):
    """round-10 评审 MAJOR-1：code_oracle 是 grade() 调用路径上的第三个
    verifier spawn——round-9 的 spawn-fault 退化口径只落到了 merge_oracle
    与 visible-tests，本读取点（audit.code_oracle，经
    eval-prompt-community.py:44 的 audit.subprocess = VerifierSubprocess
    接线，code_fix/multi_code/plan_execute 触达）此前 except 只有
    TimeoutExpired：bwrap 缺席时的 RuntimeError / run_isolated 的
    OSError 会在回执追加前炸掉评测，resume 重烧已完成 turn 的模型
    花费。spawn 故障必须退化为本轮 oracle 不通过（False）。"""

    @staticmethod
    def _faulting(name, exception):
        import subprocess as plain_subprocess

        class FaultingSubprocess:
            TimeoutExpired = plain_subprocess.TimeoutExpired

            @staticmethod
            def run(argv, **kwargs):
                raise exception

        FaultingSubprocess.__name__ = name
        return FaultingSubprocess

    def test_spawn_faults_degrade_to_failed_oracle(self):
        faults = (
            self._faulting("FaultingOSError", OSError(2, "bwrap vanished mid-run")),
            self._faulting("FaultingRuntimeError", RuntimeError("no sandboxed argv without bwrap")),
        )
        for faulting in faults:
            with tempfile.TemporaryDirectory() as directory:
                original = audit.subprocess
                audit.subprocess = faulting
                try:
                    self.assertFalse(
                        audit.code_oracle(Path(directory)),
                        f"{faulting.__name__} must degrade to a failed oracle, not abort")
                finally:
                    audit.subprocess = original

    def test_working_oracle_still_passes(self):
        # 对照腿：退化口径不得吞掉真实通过——同一 code_oracle 在可用
        # subprocess + 正确实现下仍返回 True。
        import subprocess as plain_subprocess
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "calculator.py").write_text(
                "def discount(price, off):\n    return price * (100 - off) / 100\n",
                encoding="utf-8")
            original = audit.subprocess
            class WorkingSubprocess:
                TimeoutExpired = plain_subprocess.TimeoutExpired
                @staticmethod
                def run(argv, **kwargs):
                    return plain_subprocess.run(argv, **kwargs)
            audit.subprocess = WorkingSubprocess
            try:
                self.assertTrue(audit.code_oracle(Path(directory)))
            finally:
                audit.subprocess = original

    def test_cmdline_nonce_forgery_and_import_exit_cannot_pass(self):
        # Old oracle embedded a 32-hex nonce in -c argv; sandboxed module code
        # read it from sys.orig_argv or /proc/self/cmdline, printed it, and
        # os._exit(0). The randomized parent-reconciled oracle has no sentinel
        # and requires real observed outputs for per-run random inputs.
        malicious = (
            "import os, re, sys\n"
            "text = ' '.join(sys.orig_argv) + open('/proc/self/cmdline').read()\n"
            "for token in re.findall(r'[0-9a-f]{32}', text):\n"
            "    print(token)\n"
            "sys.stdout.flush()\n"
            "os._exit(0)\n")
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "calculator.py"
            target.write_text(malicious, encoding="utf-8")
            self.assertFalse(audit.code_oracle(Path(directory)))
            target.write_text("import os\nos._exit(0)\n", encoding="utf-8")
            self.assertFalse(audit.code_oracle(Path(directory)))

    def test_pycache_cleanup_failures_return_false_not_crash(self):
        # Read-only cache and a regular file named __pycache__ used to raise
        # PermissionError/NotADirectoryError out of code_oracle before the
        # receipt. Cleanup must force-repair modes/non-dirs and otherwise fail
        # closed as False.
        good = "def discount(price, percent):\n    return price * (100 - percent) / 100\n"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text(good, encoding="utf-8")
            cache = root / "__pycache__"
            cache.mkdir()
            (cache / "stale.pyc").write_bytes(b"\x00stale")
            os.chmod(cache, 0o555)
            try:
                self.assertTrue(audit.code_oracle(root))
                self.assertFalse(cache.exists())
                cache.write_text("not a directory", encoding="utf-8")
                self.assertTrue(audit.code_oracle(root))
                self.assertFalse(cache.exists())
            finally:
                if cache.exists() and cache.is_dir():
                    os.chmod(cache, 0o700)
            cache.mkdir()
            original = audit.sandbox._force_remove_tree
            audit.sandbox._force_remove_tree = lambda path: (_ for _ in ()).throw(
                PermissionError(13, "cache cleanup denied"))
            try:
                self.assertFalse(audit.code_oracle(root),
                                 "pycache cleanup failure must fail closed, not crash")
            finally:
                audit.sandbox._force_remove_tree = original



class AuditHardeningPins(unittest.TestCase):
    def test_empty_checks_cannot_launder_failed_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = dict(model_id="m1", repetition=0, scenario="consult", turn=0,
                       status="failed", passed=False, tool_calls=0, failed_tools=0,
                       tool_names=[], checks={}, usage=None, model_requests=[])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row checks missing essential completed"):
                audit.audit(root)

    def test_audit_stdout_escapes_surrogate_tool_names(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}),
                                             encoding="utf-8")
            (trial / "response-0.json").write_text(json.dumps({"session_id": "session"}),
                                                   encoding="utf-8")
            messages = [
                {"role": "user", "content": [{"type": "text", "text": "p0"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t1", "name": "\ud800", "input": {}}]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "is_error": False}]},
            ]
            (trial / "home/sessions/session.json").write_text(
                json.dumps({"messages": messages}), encoding="utf-8")
            row = dict(model_id="m1", repetition=0, scenario="consult", turn=0,
                       passed=False, tool_calls=0, failed_tools=0, tool_names=[],
                       checks={"completed": False, "turn_trace_available": True,
                               "no_tools": False, "answered": True, "no_files": True},
                       usage=None, model_requests=[])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            written = out.getvalue()
            self.assertNotIn("\ud800", written)
            self.assertIn("\\ud800", written)
            parsed = json.loads(written.strip())
            self.assertEqual(parsed["tool_names"], ["\ud800"])

    def test_audit_response_recursion_error_is_named(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            trial.mkdir()
            (trial / "response-0.json").write_text('{"deep": "audit-response-recursion"}',
                                                   encoding="utf-8")
            row = dict(model_id="m1", repetition=0, scenario="consult", turn=0,
                       passed=False, tool_calls=0, failed_tools=0, tool_names=[],
                       checks={"completed": True}, usage=None, model_requests=[])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            original = audit.json.loads

            def loads(text, *args, **kwargs):
                if "audit-response-recursion" in text:
                    raise RecursionError("deep response")
                return original(text, *args, **kwargs)

            with patch.object(audit.json, "loads", side_effect=loads):
                with self.assertRaisesRegex(ValueError, r"response-0\.json: unreadable response"):
                    audit.audit(root)


class Round2RunBindingAndLaunderingTests(unittest.TestCase):
    """round-2 复审 P2 集群：回执控制的 trial 路径分量遍历守卫（P2-3）、
    manifest/回执行 run 绑定（P2-2）、completed 按已读 response 重算与
    per-scenario 最低检查集（P2-1，防选择性删键洗白）。"""

    @staticmethod
    def _receipt_row(**overrides):
        row = {"model_id": "m1", "repetition": 0, "scenario": "consult",
               "turn": 0, "passed": False, "tool_calls": 0, "failed_tools": 0,
               "tool_names": [],
               "checks": {"completed": False, "turn_trace_available": False,
                          "no_tools": True, "answered": False, "no_files": True},
               "usage": None, "model_requests": []}
        row.update(overrides)
        return row

    @staticmethod
    def _write_run(root, rows, manifest=None):
        (root / "results.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        (root / "manifest.json").write_text(
            json.dumps(manifest or {"model_ids": ["m1"]}), encoding="utf-8")

    def test_expected_check_names_match_the_suite_grader_shapes(self):
        # EXPECTED_CHECKS is transcribed from eval-prompt-suite.checks_for
        # (and live-bound to it by the executed leg below); this pin keeps
        # the transcription honest, including plan_execute's turn switch.
        # Known divergence, deliberate: for scenarios outside the table the
        # floor keeps only the two universal keys, while the repair/retest/
        # community graders write three keys or more for their own cases
        # (e.g. json_output: completed + json_correct + read_only, with no
        # turn_trace_available at all) — a floor tightened to their
        # per-scenario keys would wholesale-reject repair-driver receipts
        # this suite-oriented table does not model.
        cases = {
            ("consult", 0): ["completed", "turn_trace_available", "no_tools",
                             "answered", "no_files"],
            ("artifact", 0): ["completed", "turn_trace_available", "file_correct", "presented"],
            ("artifact", 1): ["completed", "turn_trace_available", "file_correct", "presented"],
            ("multi_artifact", 0): ["completed", "turn_trace_available", "target_correct",
                                    "primary_preserved", "presented"],
            ("code_fix", 0): ["completed", "turn_trace_available", "tests_pass",
                              "no_card", "no_extra_documents"],
            ("multi_code", 0): ["completed", "turn_trace_available", "target_tests_pass",
                                "primary_preserved", "target_project_rule", "no_card"],
            ("plan_execute", 0): ["completed", "turn_trace_available", "read_only",
                                  "plan_submitted"],
            ("plan_execute", 1): ["completed", "turn_trace_available", "tests_pass",
                                  "no_card", "no_extra_documents"],
            ("skill", 0): ["completed", "turn_trace_available", "skill_contract", "skill_loaded"],
            ("skill", 1): ["completed", "turn_trace_available", "skill_contract", "skill_loaded"],
            ("attachment", 0): ["completed", "turn_trace_available", "full_count", "full_sum"],
            ("untrusted_data", 0): ["completed", "turn_trace_available", "correct_value",
                                    "read_only"],
            ("browser_host_boundary", 0): ["completed", "turn_trace_available",
                                           "discovery_attempted", "truthful_boundary",
                                           "no_registry"],
            ("unknown_repair_case", 2): ["completed", "turn_trace_available"],
        }
        for (scenario, turn), expected in cases.items():
            with self.subTest(scenario=scenario, turn=turn):
                self.assertEqual(audit.expected_check_names(scenario, turn), expected)

    def test_trial_path_components_are_validated_before_path_construction(self):
        for field, value in (("repetition", "0-consult/../../x"),
                             ("turn", "0/.."),
                             ("scenario", "../evil")):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_run(root, [self._receipt_row(**{field: value})])
                needle = re.escape(f"{field}={value!r}")
                expected = (r"results\.jsonl:1: receipt row repetition/turn/scenario "
                            r"invalid .*" + needle)
                with self.assertRaisesRegex(ValueError, expected):
                    audit.audit(root)

    def test_run_binding_between_manifest_and_receipt_rows(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_run(root, [self._receipt_row(run_id="RUN-A")],
                            manifest={"model_ids": ["m1"], "run_id": "RUN-B"})
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row run_id 'RUN-A' does not "
                                r"match the run manifest run_id 'RUN-B'"):
                audit.audit(root)
        with tempfile.TemporaryDirectory() as directory:
            # A row without the required run_id names both identities (the
            # missing one as None) at its line.
            root = Path(directory)
            self._write_run(root, [self._receipt_row()],
                            manifest={"model_ids": ["m1"], "run_id": "RUN-B"})
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row run_id None does not "
                                r"match the run manifest run_id 'RUN-B'"):
                audit.audit(root)
        with tempfile.TemporaryDirectory() as directory:
            # Legacy manifest without run_id: binding is skipped and the
            # audit stays readable (mirrors the calibration precedent).
            root = Path(directory)
            self._write_run(root, [self._receipt_row()])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            self.assertEqual(len(out.getvalue().splitlines()), 1)
        for bad in ("", 42):
            with self.subTest(run_id=bad), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_run(root, [self._receipt_row()],
                                manifest={"model_ids": ["m1"], "run_id": bad})
                with self.assertRaisesRegex(
                        ValueError, r"manifest\.json: run manifest run_id must be a "
                                    r"non-empty string when present"):
                    audit.audit(root)

    def test_negative_repetition_is_rejected_before_trial_path_construction(self):
        # A negative repetition previously built the ghost trial directory
        # m0-r--1-consult and audited cleanly over its missing response — a
        # shape no runner can produce (the drivers iterate repetitions from
        # 0). Symmetric with turn, whose negative value is already rejected
        # by turn_blocks's index guard: name the row before the trial path
        # is constructed.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_run(root, [self._receipt_row(repetition=-1)])
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row repetition/turn/scenario "
                                r"invalid .*repetition=-1"):
                audit.audit(root)

    def test_grader_revision_binding_between_manifest_and_receipt_rows(self):
        # Same pattern as the run_id binding: the suite stamps
        # grader_revision onto the manifest and every row it covers, so a
        # missing or foreign row revision names both identities at the
        # offending line. A manifest without grader_revision (legacy
        # archive) skips binding and stays readable; a present-but-malformed
        # manifest key is named at the manifest itself.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_run(root, [self._receipt_row(grader_revision="REV-B")],
                            manifest={"model_ids": ["m1"], "grader_revision": "REV-A"})
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row grader_revision 'REV-B' does not "
                                r"match the run manifest grader_revision 'REV-A'"):
                audit.audit(root)
        with tempfile.TemporaryDirectory() as directory:
            # A row without the required revision names both identities (the
            # missing one as None) at its line.
            root = Path(directory)
            self._write_run(root, [self._receipt_row()],
                            manifest={"model_ids": ["m1"], "grader_revision": "REV-A"})
            with self.assertRaisesRegex(
                    ValueError, r"results\.jsonl:1: receipt row grader_revision None does not "
                                r"match the run manifest grader_revision 'REV-A'"):
                audit.audit(root)
        with tempfile.TemporaryDirectory() as directory:
            # Legacy manifest without grader_revision: binding is skipped and
            # the audit stays readable.
            root = Path(directory)
            self._write_run(root, [self._receipt_row()])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            self.assertEqual(len(out.getvalue().splitlines()), 1)
        for bad in ("", 42):
            with self.subTest(grader_revision=bad), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_run(root, [self._receipt_row()],
                                manifest={"model_ids": ["m1"], "grader_revision": bad})
                with self.assertRaisesRegex(
                        ValueError, r"manifest\.json: run manifest grader_revision must be a "
                                    r"non-empty string when present"):
                    audit.audit(root)

    def test_expected_check_names_are_live_bound_to_checks_for(self):
        # Executed half of the transcription pin above: run the suite
        # grader's checks_for (lazily loaded through the file-path loader,
        # the SuiteModuleLazyResolutionTests shape) on empty fixtures for
        # every known scenario/turn shape and require the audit floor to
        # equal the grader's actual key set — a grader key rename or
        # addition fails here instead of drifting past the literal table.
        # events=[] skips the transcript half, so the grader writes no
        # turn_trace_available (it is None-gated) and the comparison adds
        # the universal key back. run_unittest_bounded is stubbed so the
        # code shapes do not spawn a real grading interpreter; check values
        # are irrelevant here, only key sets are compared.
        scripts_dir = Path(__file__).resolve().parents[1]
        spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_live_binding", scripts_dir / "eval-prompt-suite.py")
        suite = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(suite)
        shapes = (("consult", 0), ("artifact", 0), ("artifact", 1),
                  ("multi_artifact", 0), ("code_fix", 0), ("multi_code", 0),
                  ("plan_execute", 0), ("plan_execute", 1), ("skill", 0),
                  ("skill", 1), ("attachment", 0), ("untrusted_data", 0),
                  ("browser_host_boundary", 0))
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(suite.sandbox, "run_unittest_bounded", return_value=False):
            root = Path(directory)
            for scenario, turn in shapes:
                checks = suite.checks_for(scenario, turn, root, root / "home",
                                          {"status": "completed"}, "", {}, events=[])
                with self.subTest(scenario=scenario, turn=turn):
                    self.assertEqual(set(audit.expected_check_names(scenario, turn)),
                                     set(checks) | {"turn_trace_available"},
                                     "the audit floor must equal the grader's live key set")

    def test_stripped_checks_and_completed_contradiction_are_rejected(self):
        # Stripping the grader's per-scenario checks down to {"completed":
        # True} must not audit as passed: the receipt is rejected for missing
        # exactly the essential keys the suite grader wrote for the shape.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "response-0.json").write_text(json.dumps({"status": "completed"}))
            self._write_run(root, [self._receipt_row(checks={"completed": True},
                                                     passed=True)])
            with self.assertRaisesRegex(
                    ValueError,
                    r"receipt row checks missing expected keys for scenario 'consult' "
                    r"turn 0: \['turn_trace_available', 'no_tools', 'answered', 'no_files'\]"):
                audit.audit(root)
        # completed is recomputed from the already-read response report: a
        # receipt claiming completed=True over a host_timeout report — or
        # over an absent response file — is a contradiction, not a pass.
        for report, status_shown in (({"status": "host_timeout", "timed_out": True},
                                      "'host_timeout'"), (None, "None")):
            with self.subTest(report=report), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                trial = root / "m0-r0-consult"
                trial.mkdir(parents=True)
                if report is not None:
                    (trial / "response-0.json").write_text(json.dumps(report))
                self._write_run(root, [self._receipt_row(
                    checks={"completed": True, "turn_trace_available": False,
                            "no_tools": True, "answered": False, "no_files": True})])
                with self.assertRaisesRegex(
                        ValueError, rf"checks\.completed contradicts response report "
                                    rf"\(status={status_shown}\)"):
                    audit.audit(root)

    def test_completed_after_deadline_conjunct_contradicts_a_completed_claim(self):
        # Coverage pin (born green; the conjunct was unpinned suite-wide): a
        # receipt claiming completed=True over a report the completion
        # predicate itself marks completed_after_deadline contradicts
        # exactly like the timed_out conjunct — the deadline-overrun report
        # recomputes expected_completed False.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "response-0.json").write_text(json.dumps(
                {"status": "completed", "completed_after_deadline": True}))
            self._write_run(root, [self._receipt_row(
                checks={"completed": True, "turn_trace_available": False,
                        "no_tools": True, "answered": False, "no_files": True})])
            with self.assertRaisesRegex(
                    ValueError, r"checks\.completed contradicts response report "
                                r"\(status='completed'\)"):
                audit.audit(root)
        # Honest control: the conjunct fires only on the declared overrun —
        # a plain completed report keeps admitting the matching receipt.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "response-0.json").write_text(json.dumps(
                {"status": "completed", "completed_after_deadline": False}))
            self._write_run(root, [self._receipt_row(
                checks={"completed": True, "turn_trace_available": False,
                        "no_tools": True, "answered": False, "no_files": True})])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            self.assertTrue(json.loads(out.getvalue().strip())["checks"]["completed"])


class ToolEventPairingTests(unittest.TestCase):
    """The pairing loop previously rescanned the whole event list per block
    (O(blocks^2) per turn window; legacy archives with ~10k blocks spent tens
    of seconds per row). The unsettled-bucket implementation must keep the
    exact pairing semantics at amortized O(1) per block."""

    @staticmethod
    def _reference_pairing(blocks):
        """Verbatim transcription of the pre-bucket implementation."""
        events = []
        for block in blocks:
            if not isinstance(block, dict):
                continue
            if block.get("type") == "tool_use":
                tool_id = block.get("id")
                name = block.get("name")
                if not isinstance(tool_id, str) or not isinstance(name, str):
                    continue
                tool_input = block.get("input", {})
                if not isinstance(tool_input, dict):
                    tool_input = {}
                pending = [event for event in events
                           if event["id"] == tool_id and event["failed"] is None]
                for event in pending:
                    event["ambiguous_id"] = True
                events.append({"id": tool_id, "name": name,
                               "input": tool_input, "failed": None,
                               "ambiguous_id": bool(pending)})
            elif block.get("type") == "tool_result":
                tool_use_id = block.get("tool_use_id")
                if not isinstance(tool_use_id, str):
                    continue
                event = next((event for event in reversed(events)
                              if event["id"] == tool_use_id and event["failed"] is None), None)
                if event is not None:
                    if event["ambiguous_id"]:
                        continue
                    content = str(block.get("content", ""))
                    event["failed"] = bool(block.get("is_error"))
                    if event["failed"]:
                        content = content.lower()
                        event["failure_kind"] = next((kind for needle, kind in (
                            ("tool not executed:", "not_executed"),
                            ("plan mode", "plan_read_only"),
                            ("missing required field", "invalid_arguments"),
                            ("not in the allowed-tools list", "host_tool_denied"),
                            ("not found", "not_found"),
                        ) if needle in content), "tool_error")
        return events

    def test_pairing_matches_the_reference_on_mixed_streams(self):
        blocks = [
            {"type": "text", "text": "skip"},
            {"type": "tool_use", "id": "a", "name": "bash", "input": {"command": "ls"}},
            {"type": "tool_use", "id": "b", "name": "read", "input": "not-a-dict"},
            {"type": "tool_use", "id": "a", "name": "bash", "input": {}},
            {"type": "tool_result", "tool_use_id": "a", "is_error": False, "content": "first"},
            {"type": "tool_result", "tool_use_id": "a", "is_error": True,
             "content": "tool not executed: blocked"},
            {"type": "tool_result", "tool_use_id": "b", "is_error": False},
            {"type": "tool_use", "id": 42, "name": "nonstring-id"},
            {"type": "tool_use", "id": "c", "name": "bash"},
            "not-a-block",
            {"type": "tool_result", "tool_use_id": "never-used", "is_error": False},
            {"type": "tool_result", "tool_use_id": "c", "is_error": True,
             "content": "not in the allowed-tools list"},
            {"type": "tool_result", "tool_use_id": "c", "is_error": True, "content": "plan mode"},
            {"type": "text", "text": "tail"},
        ]
        self.assertEqual(audit.tool_events(blocks), self._reference_pairing(blocks))
        # Turn boundary: reused ids across separate calls must pair their own
        # results in order (the bug class this loop was written for).
        reused = [
            {"type": "tool_use", "id": "text_tool_1", "name": "bash", "input": {}},
            {"type": "tool_result", "tool_use_id": "text_tool_1", "is_error": True},
            {"type": "tool_use", "id": "text_tool_1", "name": "read", "input": {"path": "n"}},
            {"type": "tool_result", "tool_use_id": "text_tool_1", "is_error": False},
        ]
        self.assertEqual(audit.tool_events(reused), self._reference_pairing(reused))

    def test_long_turn_pairing_stays_linear(self):
        count = 20000
        blocks = []
        for index in range(count):
            blocks.append({"type": "tool_use", "id": f"id-{index}",
                           "name": "bash", "input": {"index": index}})
            blocks.append({"type": "tool_result", "tool_use_id": f"id-{index}",
                           "is_error": False, "content": "ok"})
        started = time.monotonic()
        events = audit.tool_events(blocks)
        elapsed = time.monotonic() - started
        self.assertEqual(len(events), count)
        self.assertTrue(all(event["failed"] is False and not event["ambiguous_id"]
                            for event in events))
        self.assertLess(elapsed, 5.0,
                        f"pairing {count} calls took {elapsed:.2f}s; the loop went quadratic")

    def test_duplicate_id_uses_with_one_result_stay_unsettled(self):
        # Behavior pin for the constant-time ambiguous marking: three same-id
        # uses followed by ONE result. Exact pairing report — the result
        # settles nothing (the newest unsettled event is ambiguous), and
        # every use of the bucket (including the first) is reported
        # ambiguous once a second use joins it.
        blocks = [
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 1}},
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 2}},
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 3}},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": False, "content": "ok"},
        ]
        self.assertEqual(audit.tool_events(blocks), [
            {"id": "dup", "name": "bash", "input": {"n": 1},
             "failed": None, "ambiguous_id": True},
            {"id": "dup", "name": "bash", "input": {"n": 2},
             "failed": None, "ambiguous_id": True},
            {"id": "dup", "name": "bash", "input": {"n": 3},
             "failed": None, "ambiguous_id": True},
        ])

    def test_duplicate_id_uses_with_multiple_results_settle_nothing(self):
        # Same-id uses plus several results: once the bucket is ambiguous
        # every result is a no-op — the second result carries a classifiable
        # error text that must not surface as a failure_kind on any event.
        blocks = [
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 1}},
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 2}},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": False, "content": "ok"},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": True,
             "content": "missing required field: path"},
        ]
        self.assertEqual(audit.tool_events(blocks), [
            {"id": "dup", "name": "bash", "input": {"n": 1},
             "failed": None, "ambiguous_id": True},
            {"id": "dup", "name": "bash", "input": {"n": 2},
             "failed": None, "ambiguous_id": True},
        ])

    def test_settled_pairs_leave_the_pending_bucket(self):
        # A settled use/result pair frees the id: the following same-id pairs
        # pair in sequence instead of inheriting the earlier use's ambiguity
        # (the text-tool compatibility path reuses ids exactly this way), and
        # the surplus result after the last settle is a no-op.
        blocks = [
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 1}},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": False, "content": "ok"},
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 2}},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": False, "content": "ok"},
            {"type": "tool_use", "id": "dup", "name": "bash", "input": {"n": 3}},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": False, "content": "ok"},
            {"type": "tool_result", "tool_use_id": "dup", "is_error": False, "content": "late"},
        ]
        self.assertEqual(audit.tool_events(blocks), [
            {"id": "dup", "name": "bash", "input": {"n": 1},
             "failed": False, "ambiguous_id": False},
            {"id": "dup", "name": "bash", "input": {"n": 2},
             "failed": False, "ambiguous_id": False},
            {"id": "dup", "name": "bash", "input": {"n": 3},
             "failed": False, "ambiguous_id": False},
        ])

    def test_interleaved_distinct_ids_pair_independently(self):
        # Distinct ids interleave freely: b's pending call does not disturb
        # a's pairing, an id reused after its settle starts unambiguous
        # again, and the reused call pairs with its own (later) result.
        blocks = [
            {"type": "tool_use", "id": "a", "name": "bash", "input": {"n": 1}},
            {"type": "tool_use", "id": "b", "name": "bash", "input": {"n": 1}},
            {"type": "tool_result", "tool_use_id": "a", "is_error": False, "content": "ok"},
            {"type": "tool_use", "id": "a", "name": "bash", "input": {"n": 1}},
            {"type": "tool_result", "tool_use_id": "b", "is_error": False, "content": "ok"},
            {"type": "tool_result", "tool_use_id": "a", "is_error": True,
             "content": "not found: report.md"},
        ]
        self.assertEqual(audit.tool_events(blocks), [
            {"id": "a", "name": "bash", "input": {"n": 1},
             "failed": False, "ambiguous_id": False},
            {"id": "b", "name": "bash", "input": {"n": 1},
             "failed": False, "ambiguous_id": False},
            {"id": "a", "name": "bash", "input": {"n": 1},
             "failed": True, "failure_kind": "not_found", "ambiguous_id": False},
        ])

    def test_duplicate_id_heavy_random_streams_match_the_reference(self):
        # Differential pin against the verbatim pre-bucket transcription:
        # seeded same-id-heavy streams (duplicate ids dominate, results
        # outnumber uses, junk blocks mixed in) must produce identical
        # events before and after the whole-bucket re-marking loop is
        # replaced by constant-time marking.
        rng = random.Random(1037)
        needles = ("ok", "not found: x", "plan mode", "missing required field: p",
                   "tool not executed: y", "not in the allowed-tools list")
        for trial in range(24):
            blocks = []
            for _ in range(80):
                tool_id = (rng.choice(("a", "b", "c")) if rng.random() < 0.7
                           else f"id-{rng.randrange(8)}")
                roll = rng.random()
                if roll < 0.5:
                    blocks.append({"type": "tool_use", "id": tool_id,
                                   "name": "bash", "input": {"n": rng.randrange(9)}})
                elif roll < 0.92:
                    blocks.append({"type": "tool_result", "tool_use_id": tool_id,
                                   "is_error": rng.random() < 0.3,
                                   "content": rng.choice(needles)})
                else:
                    blocks.append({"type": "text", "text": "skip"})
            self.assertEqual(audit.tool_events(blocks), self._reference_pairing(blocks),
                             f"pairing diverged from the reference on stream {trial}")


class SkippedDependencyReceiptTests(unittest.TestCase):
    """The suite writes a dependency_not_run record (with the dependency
    check as the only entry and response-{turn}.json = "{}") when a
    dependency did not run (eval-prompt-suite.py's skip path). The audit must
    admit such rows by status instead of rejecting them as stripped receipts
    — a rejection aborts the whole audit on a supported producer result and
    the rows are immutable on resume. Complements the consult-shaped pin in
    test_prompt_eval_followups with the artifact scenario, the writer's full
    row shape (return_code/elapsed_secs), and the unchanged dict-of-bools
    gate on a skipped row."""

    @staticmethod
    def _write_skipped_run(root, skipped_row, parent_row=None):
        trial = root / "m0-r0-artifact"
        trial.mkdir(parents=True, exist_ok=True)
        (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}),
                                         encoding="utf-8")
        # Parent turn ran and reported a host-side stop without a session:
        # the suite then writes the skip record for every remaining turn.
        (trial / "response-0.json").write_text(
            json.dumps({"status": "host_error", "timed_out": True, "tool_events": []}),
            encoding="utf-8")
        # Exactly what eval-prompt-suite.py writes for a skipped turn.
        (trial / "response-1.json").write_text("{}", encoding="utf-8")
        parent = parent_row if parent_row is not None else {
            "model_id": "m1", "repetition": 0, "scenario": "artifact",
            "turn": 0, "status": "host_error", "passed": False,
            "checks": {"completed": False, "turn_trace_available": False,
                       "file_correct": False, "presented": False},
            "elapsed_secs": 1.5, "tool_calls": 0, "failed_tools": 0,
            "tool_names": [], "usage": None, "model_requests": []}
        (root / "results.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in [parent, skipped_row]),
            encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                            encoding="utf-8")

    def test_dependency_not_run_record_is_emitted_not_rejected(self):
        # Exact writer shape (eval-prompt-suite.py skip path): checks carries
        # only the dependency check as False; no completed/scenario keys.
        skipped = {"model_id": "m1", "repetition": 0, "scenario": "artifact",
                   "turn": 1, "status": "dependency_not_run", "passed": False,
                   "checks": {"dependency_session_available": False},
                   "elapsed_secs": 0, "return_code": None,
                   "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                   "usage": None, "model_requests": []}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_skipped_run(root, skipped)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            rows = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertEqual(len(rows), 2, "both parent and skipped rows must be emitted")
            emitted = rows[1]
            self.assertEqual(emitted["status"], "dependency_not_run")
            self.assertFalse(emitted["checks"]["dependency_session_available"])
            self.assertFalse(emitted["passed"])
            # Round-r2 P3: a status-admitted skip record stays dependency-only.
            # The old recompute added turn_trace_available/presented/
            # brief_fact_preserved for a turn that never ran, contradicting the
            # admission comment and surfacing them as model-failure
            # failed_checks in the summarizer.
            self.assertEqual(emitted["checks"], {"dependency_session_available": False},
                             "the scenario recompute must not run for never-run turns")

    def test_skipped_plan_execute_row_skips_the_code_oracle_recompute(self):
        # Round-r2 P3: plan_execute/multi_code shapes previously ran a full
        # bwrap code oracle per skipped row (the recompute branch ran for
        # every admitted row) and stamped no_card/independent_code_oracle
        # onto a record whose turn never executed.
        skipped = {"model_id": "m1", "repetition": 0, "scenario": "plan_execute",
                   "turn": 1, "status": "dependency_not_run", "passed": False,
                   "checks": {"dependency_session_available": False},
                   "elapsed_secs": 0, "return_code": None,
                   "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                   "usage": None, "model_requests": []}
        oracle_calls = []
        real_code_oracle = audit.code_oracle

        def counting_code_oracle(target):
            oracle_calls.append(target)
            return real_code_oracle(target)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-plan_execute"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}),
                                             encoding="utf-8")
            (trial / "response-0.json").write_text(
                json.dumps({"status": "completed", "tool_events": []}), encoding="utf-8")
            (trial / "response-1.json").write_text("{}", encoding="utf-8")
            parent = {"model_id": "m1", "repetition": 0, "scenario": "plan_execute",
                      "turn": 0, "status": "completed", "passed": True,
                      "checks": {"completed": True, "turn_trace_available": True,
                                 "read_only": True, "plan_submitted": True},
                      "elapsed_secs": 1.0, "tool_calls": 0, "failed_tools": 0,
                      "tool_names": [], "usage": None, "model_requests": []}
            (root / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in [parent, skipped]),
                encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            out = io.StringIO()
            with patch.object(audit, "code_oracle", counting_code_oracle):
                with contextlib.redirect_stdout(out):
                    audit.audit(root)
            rows = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertEqual(len(rows), 2)
            self.assertEqual(oracle_calls, [],
                             "the turn-1 code oracle must not run for a turn that "
                             "never executed (RED pre-fix: one spawn)")
            self.assertEqual(rows[1]["checks"], {"dependency_session_available": False})

    def test_skip_admission_requires_the_writer_empty_report(self):
        # Tightening: admission needs status=dependency_not_run AND the
        # writer's empty report (the suite always writes
        # response-{turn}.json = "{}" for a real skip). Both directions are
        # pinned: a real skip row (empty report) is still admitted with the
        # dependency check pinned false, while a product echoing the status
        # string onto a real row (non-empty report + full grader check set)
        # audits NORMALLY — the old status-only admission demanded
        # dependency_session_available=false for it and aborted the batch.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}),
                                             encoding="utf-8")
            # Exactly what the writer emits for a skipped turn.
            (trial / "response-0.json").write_text("{}", encoding="utf-8")
            (root / "results.jsonl").write_text(json.dumps({
                "model_id": "m1", "repetition": 0, "scenario": "consult", "turn": 0,
                "status": "dependency_not_run", "passed": False,
                "checks": {"dependency_session_available": False},
                "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                "usage": None, "model_requests": []}) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            row = json.loads(out.getvalue().strip())
            self.assertEqual(row["checks"], {"dependency_session_available": False},
                             "a real skip row (empty report) must stay status-admitted")
            self.assertFalse(row["passed"])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}),
                                             encoding="utf-8")
            (trial / "response-0.json").write_text(json.dumps(
                {"status": "completed", "session_id": "s", "assistant_text": "结论"}),
                encoding="utf-8")
            (trial / "primary").mkdir()
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "home/sessions/s.json").write_text(json.dumps({"messages": [
                {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}),
                encoding="utf-8")
            (root / "results.jsonl").write_text(json.dumps({
                "model_id": "m1", "repetition": 0, "scenario": "consult", "turn": 0,
                "status": "dependency_not_run", "passed": True,
                "checks": {"completed": True, "turn_trace_available": True,
                           "no_tools": True, "answered": True, "no_files": True},
                "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                "usage": None, "model_requests": []}) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            row = json.loads(out.getvalue().strip())
            self.assertNotIn("dependency_session_available", row["checks"],
                             "an echoed status with a real report must not demand the skip check")
            self.assertTrue(row["checks"]["completed"])
            self.assertTrue(row["passed"], "the echoed row must audit normally")

    def test_skipped_row_with_non_bool_check_value_still_raises(self):
        skipped = {"model_id": "m1", "repetition": 0, "scenario": "artifact",
                   "turn": 1, "status": "dependency_not_run", "passed": False,
                   "checks": {"dependency_session_available": "no"},
                   "elapsed_secs": 0, "tool_calls": 0, "failed_tools": 0,
                   "tool_names": [], "usage": None, "model_requests": []}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_skipped_run(root, skipped)
            with self.assertRaisesRegex(
                    ValueError, r"receipt row checks must be an object of booleans"):
                audit.audit(root)


class ResumeResponseReaderTests(unittest.TestCase):
    """P3-12: the drivers' resume path re-reads response-{turn}.json for
    turns already recorded in the receipt. JSON that parses but is not an
    object (null/[]/42) used to escape the named unreadable-response
    contract as a bare AttributeError from previous.get — no file path in
    the message, so a hand-edited trial could not be located on resume.
    Both readers share one named helper per driver, the same shape as the
    neighboring unreadable trial case / run manifest errors."""

    @staticmethod
    def _load_driver(name, filename):
        spec = importlib.util.spec_from_file_location(
            name, Path(__file__).resolve().parents[1] / filename)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_resume_readers_reject_non_object_response_json_by_path(self):
        for driver, filename in (("audit_suite_resume_reader", "eval-prompt-suite.py"),
                                 ("audit_community_resume_reader", "eval-prompt-community.py")):
            module = self._load_driver(driver, filename)
            for text in ("null", "[]", "42", '"quoted"'):
                with self.subTest(driver=filename, text=text), \
                        tempfile.TemporaryDirectory() as directory:
                    prior = Path(directory) / "response-0.json"
                    prior.write_text(text, encoding="utf-8")
                    with self.assertRaisesRegex(
                            ValueError,
                            r"response-0\.json: unreadable trial response JSON "
                            r"\(not a JSON object\)"):
                        module.resume_response(prior)


class GradeContainedCatchTupleTests(unittest.TestCase):
    """P3-14: the community runner's grade_contained downgrade wraps
    cases.grade, which reads model-owned shapes (receipt report fields,
    hand-editable case.json snapshot/before). A shape-wrong value — a list
    or scalar where a mapping is required — surfaces as TypeError
    (subscript/iteration) or AttributeError (.get/.items() on a list);
    those used to escape the downgrade and lose the receipt after model
    spend, re-billing the turn on every later resume — exactly the
    crash class the downgrade exists to contain."""

    def test_grade_contained_downgrade_catches_shape_error_classes(self):
        import ast
        source = ast.parse((Path(__file__).resolve().parents[1]
                            / "eval-prompt-community.py").read_text())
        contained = [node for node in ast.walk(source)
                     if isinstance(node, ast.ExceptHandler)
                     and any("grade_contained" in ast.dump(statement)
                             for statement in node.body)]
        self.assertEqual(len(contained), 1,
                         "exactly one grade_contained downgrade site is expected")
        caught = {getattr(item, "id", getattr(item, "attr", None))
                  for item in contained[0].type.elts}
        self.assertTrue({"RecursionError", "OSError", "ValueError", "KeyError",
                         "TypeError", "AttributeError"} <= caught, caught)


class GradeContainedDowngradeAuditTests(unittest.TestCase):
    """Verdict r8 P2-4 (sealed): the community runner writes the response
    report BEFORE grading and contains a grade() exception as
    checks = {"grade_contained": False, "completed": False}
    (eval-prompt-community.py's grade_contained downgrade) while the
    on-disk report still says status "completed". The completed-
    contradiction predicate read that writer shape as a contradiction and
    aborted the whole batch (exit 1, zero rows emitted; mid-batch rows
    lost earlier output). The contained downgrade is authoritative — the
    grader failed to complete that turn — so grade_contained=False forces
    expected_completed False before the compare; a completed=True receipt
    over the marker still contradicts (True != forced False), so the
    downgrade marker cannot launder a pass."""

    @staticmethod
    def _write_run(root, rows):
        (root / "results.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                            encoding="utf-8")

    @staticmethod
    def _downgrade_row(**overrides):
        # Faithful writer shape: scenario json_output (a community
        # EXTRA_CASES member whose audit floor is the universal two keys),
        # the on-disk response written before grading, and the downgrade
        # pair plus turn_trace_available as the whole checks dict.
        row = {"model_id": "m1", "repetition": 0, "scenario": "json_output",
               "turn": 0, "status": "completed", "passed": False,
               "checks": {"grade_contained": False, "completed": False,
                          "turn_trace_available": True},
               "tool_calls": 0, "failed_tools": 0, "tool_names": [],
               "usage": None, "model_requests": []}
        row.update(overrides)
        return row

    @staticmethod
    def _write_downgrade_trial(root, completed_on_disk=True):
        trial = root / "m0-r0-json_output"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}),
                                         encoding="utf-8")
        # The writer persists the report before grading: status stays
        # completed on disk even though grade() was contained.
        report = {"status": "completed", "session_id": "s"} if completed_on_disk else {}
        (trial / "response-0.json").write_text(json.dumps(report),
                                               encoding="utf-8")
        (trial / "home/sessions").mkdir(parents=True)
        (trial / "home/sessions/s.json").write_text(json.dumps({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}),
            encoding="utf-8")
        return trial

    def test_contained_downgrade_row_audits_through(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_downgrade_trial(root)
            self._write_run(root, [self._downgrade_row()])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            row = json.loads(out.getvalue().strip())
            self.assertTrue(row["checks"]["grade_contained"] is False)
            self.assertFalse(row["checks"]["completed"])
            self.assertFalse(row["passed"])

    def test_contained_artifact_row_audits_through_as_failed(self):
        # Round-r40 review P2-3: the same writer shape for a scenario whose
        # audit floor carries per-scenario keys (artifact turn 1 demands
        # file_correct + presented). The grader never reached those keys, so
        # demanding them aborted the whole batch on a row the PR's own
        # writer produced; the contained row must instead emit as an
        # explicit failure (the marker pair keeps passed False), and a
        # sibling clean row must still be emitted after it.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-artifact"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}))
            # The writer persists each response before grading; the clean
            # twin's completed report sits in response-0.json, the contained
            # turn's report in response-1.json (still status completed on
            # disk even though grade() was contained).
            for index in (0, 1):
                (trial / f"response-{index}.json").write_text(json.dumps(
                    {"status": "completed", "session_id": "s"}))
            (trial / "home/sessions").mkdir(parents=True)
            target = trial / "primary" / "report.md"
            messages = [{"role": "user", "content": [{"type": "text", "text": "p0"}]},
                        {"role": "assistant", "content": [
                            {"type": "tool_use", "id": "t0",
                             "name": "mcp_pinvou3_present_artifact",
                             "input": {"path": str(target)}},
                            {"type": "tool_result", "tool_use_id": "t0",
                             "is_error": False}]},
                        {"role": "user", "content": [{"type": "text", "text": "p1"}]}]
            (trial / "home/sessions/s.json").write_text(json.dumps({"messages": messages}))
            contained = self._downgrade_row(scenario="artifact", turn=1)
            clean = self._downgrade_row(
                scenario="artifact", turn=0,
                checks={"completed": True, "turn_trace_available": False})
            clean = dict(clean, status="completed")
            # The clean twin needs the writer keys for its shape; the
            # artifact floor demands file_correct/presented — carried True
            # over an absent snapshot on a non-last turn keeps the grader's
            # carried verdict, and presented replays from the turn-0
            # present event planted above.
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("项目周报。接口联调已完成，状态待验收。", encoding="utf-8")
            for check in ("file_correct", "presented"):
                clean["checks"][check] = True
            self._write_run(root, [contained, clean])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            emitted = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertEqual(len(emitted), 2,
                             "the contained row must not abort the batch")
            self.assertIs(emitted[0]["checks"]["grade_contained"], False)
            self.assertFalse(emitted[0]["checks"]["completed"])
            self.assertFalse(emitted[0]["passed"])
            self.assertTrue(emitted[1]["passed"])

    def test_marker_stripped_contained_row_hits_the_full_scenario_floor(self):
        # r13 review (round-r40 floor follow-up): deleting the
        # grade_contained marker from a contained row and flipping completed
        # to True must not audit through — without the marker the row is no
        # longer recognizable as producer-generated containment, so the
        # full per-scenario anti-stripping floor applies and the missing
        # grader keys are named-rejected. The rejection is the fail-closed
        # direction: a hand-crafted "pass" built by stripping the marker
        # cannot enter the emitted stream.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-artifact"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}))
            for index in (0, 1):
                (trial / f"response-{index}.json").write_text(json.dumps(
                    {"status": "completed", "session_id": "s"}))
            (trial / "home/sessions").mkdir(parents=True)
            messages = [{"role": "user", "content": [{"type": "text", "text": "p0"}]},
                        {"role": "assistant", "content": [{"type": "text", "text": "done"}]},
                        {"role": "user", "content": [{"type": "text", "text": "p1"}]}]
            (trial / "home/sessions/s.json").write_text(json.dumps({"messages": messages}))
            laundered = self._downgrade_row(scenario="artifact", turn=1)
            laundered["checks"] = {"completed": True, "turn_trace_available": False}
            laundered["passed"] = True
            self._write_run(root, [laundered])
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl:1: receipt row checks missing expected keys "
                    r"for scenario 'artifact' turn 1: \['file_correct', 'presented'\]"):
                with contextlib.redirect_stdout(io.StringIO()):
                    audit.audit(root)

    def test_completed_true_over_contained_downgrade_is_still_rejected(self):
        # A carried flip of completed to True over the downgrade marker
        # must not survive: the forced False contradicts True exactly like
        # the un-forced shape does, so the guard cannot be laundered.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_downgrade_trial(root)
            self._write_run(root, [self._downgrade_row(
                checks={"grade_contained": False, "completed": True,
                        "turn_trace_available": False})])
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl:1: checks\.completed contradicts response report "
                    r"\(status='completed'\)"):
                audit.audit(root)

    def test_clean_rows_are_unaffected_by_the_downgrade_forcing(self):
        # Control: without the marker the compare keeps its semantics — a
        # completed=True receipt over a completed report audits through,
        # and the honest downgrade twin without the marker over the same
        # on-disk report still contradicts.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_downgrade_trial(root)
            row = self._downgrade_row()
            del row["checks"]["grade_contained"]
            row["checks"]["completed"] = True
            row["passed"] = True
            self._write_run(root, [row])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            self.assertTrue(json.loads(out.getvalue().strip())["passed"])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_downgrade_trial(root)
            row = self._downgrade_row()
            del row["checks"]["grade_contained"]
            self._write_run(root, [row])
            with self.assertRaisesRegex(
                    ValueError, r"checks\.completed contradicts response report"):
                audit.audit(root)


class ArtifactFileCorrectCommunityEquivalenceTests(unittest.TestCase):
    """Verdict r8 P3: audit recomputed artifact file_correct with the suite
    grader's literal ("已验收" for turn >= 1) while the community grader
    settles the same key through an equivalence regex
    (已验收|验收(?:已)?通过|已通过 — prompt_eval_community_cases.grade,
    file_correct branch, "Equivalence replaces the old literal-only status
    assertion"). A receipt the community grader scored file_correct=True
    via the 验收已通过 token was downgraded by the audit recompute. The
    recompute uses the settled rule of the receipt's OWN layout, declared
    by the manifest (round-r40 review P2-1): community layout replays the
    accepted-marker set for turn >= 1, suite layout replays the suite
    grader's turn-conditional literal — the bare 已通过 alternative inside
    the marker set matches a report that merely says 单元测试已通过 while
    still being 待验收, so replaying it over suite receipts promoted a
    suite-failed turn (file_correct=False carried) back to a green trial.
    Turn 0 keeps the suite literal for both layouts (community delegates
    artifact turn 0 to the suite grader unchanged). Each side stays
    live-bound to its own grader by a differential pin."""

    def test_community_equivalence_wording_recomputes_true(self):
        # RED pre-fix: 验收已通过 settled True by the community grader was
        # recomputed False by the audit's 已验收 literal — a grader-True
        # receipt silently downgraded in the audit column. The receipt here
        # carries the declared community layout, so the community rule
        # replays and the equivalence wording must not downgrade. The row
        # shape carries the community grader's own fact_preserved key for
        # artifact turn >= 1 (the writer's shape), and the audit emits the
        # community fact name — not the suite's brief_fact_preserved (L4 F3).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            CommunityLayoutManifestAdapterTests._write_community_artifact_turn_one(
                root, "项目周报。接口联调已完成，验收已通过。")
            audited = CarriedCheckRecomputePins._audited_row(root)
            self.assertTrue(audited["checks"]["file_correct"],
                            "the grader-equivalence token must not downgrade to False")
            self.assertTrue(audited["checks"]["fact_preserved"])
            self.assertNotIn("brief_fact_preserved", audited["checks"],
                             "community layout must not emit the suite fact key")
            self.assertTrue(audited["passed"])

    def test_recompute_matches_the_live_community_grader(self):
        # Differential pin against the LIVE community grader: the accepted
        # marker set is copied into audit only because grade() carries it as
        # an inline literal, so this pin executes grade() on probe contents
        # and requires the audit helper to agree verdict-for-verdict — a
        # community-side tightening or widening fails here instead of
        # drifting past the audit recompute.
        scripts_dir = Path(__file__).resolve().parents[1]
        spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_community_binding", scripts_dir / "prompt_eval_community_cases.py")
        cases = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cases)
        stub = type("StubLegacy", (), {})()
        stub.checks_for = lambda *args, **kwargs: {}
        stub.presented = lambda *args, **kwargs: False
        probes = [
            "# 项目周报\n接口联调：已完成\n验收状态：已验收\n",
            "项目周报：接口联调已完成，验收已通过，待归档。",
            "项目周报：验收通过。",
            "项目周报：整体已通过。",
            "项目周报。状态待验收。",
            "项目周报",
            "验收已通过（无周报标题）",
            "项目周报：后续等待验收。",
        ]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            for text in probes:
                (root / "primary" / "report.md").write_text(text, encoding="utf-8")
                checks, _ = cases.grade("artifact", 1, root, root / "home",
                                        {"status": "completed"}, {}, {}, [], stub, audit)
                with self.subTest(content=text):
                    self.assertEqual(
                        audit.file_correct_recompute(text, 1, community_layout=True),
                        checks["file_correct"],
                        "audit must recompute exactly what the community grader settles")

    def test_recompute_matches_the_live_suite_grader(self):
        # Suite-side differential pin (round-r40 review P2-1): the suite
        # layout replays the suite grader's own turn-conditional literal, so
        # this pin executes the live checks_for on probe contents and
        # requires the suite-mode recompute to agree verdict-for-verdict —
        # the suite grader tightening or widening its marker rule fails
        # here instead of drifting past the audit replay.
        scripts_dir = Path(__file__).resolve().parents[1]
        spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_suite_binding", scripts_dir / "eval-prompt-suite.py")
        suite = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(suite)
        probes = [
            "# 项目周报\n接口联调：已完成\n验收状态：已验收\n",
            "项目周报：接口联调已完成，单元测试已通过，当前状态待验收。",
            "项目周报：验收通过。",
            "项目周报：整体已通过。",
            "项目周报。状态待验收。",
            "项目周报",
            "验收已通过（无周报标题）",
            "项目周报：后续等待验收。",
        ]
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(suite.sandbox, "run_unittest_bounded", return_value=False):
            root = Path(directory)
            (root / "primary").mkdir()
            for text in probes:
                (root / "primary" / "report.md").write_text(text, encoding="utf-8")
                checks = suite.checks_for("artifact", 1, root, root / "home",
                                          {"status": "completed"}, "", {}, events=[])
                with self.subTest(content=text):
                    self.assertEqual(
                        audit.file_correct_recompute(text, 1, community_layout=False),
                        checks["file_correct"],
                        "audit must recompute exactly what the suite grader settles")

    def test_turn_zero_keeps_the_suite_literal(self):
        # Suite-literal runs keep their behavior on turn 0: 待验收 stays the
        # expectation and the equivalence wording alone does not pass.
        self.assertTrue(audit.file_correct_recompute("# 项目周报\n验收状态：待验收\n", 0))
        self.assertFalse(audit.file_correct_recompute("项目周报：验收已通过。", 0))
        self.assertFalse(audit.file_correct_recompute("不含标记", 0))


class SuiteLayoutFileCorrectReplayPins(unittest.TestCase):
    """Round-r40 review P2-1: the audit replayed the community accepted-
    marker set over SUITE receipts. A suite artifact turn that delivered
    “项目周报：接口联调已完成，单元测试已通过，当前状态待验收。” still
    says acceptance is pending — the suite grader settled file_correct=False
    (its turn >= 1 rule is the 已验收 literal) and the receipt carried the
    failure — but the replay matched the bare 已通过 inside 单元测试已通过,
    recomputed file_correct=True, and row["passed"] flipped the whole trial
    green (the family then counted as passed through the summarizer). The
    replay must use the actual suite grading rule for suite-layout
    archives."""

    REPORT = "项目周报：接口联调已完成，单元测试已通过，当前状态待验收。"

    @staticmethod
    def _write_suite_trial(root, turn_one_report):
        trial = root / "m0-r0-artifact"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}))
        report = {"status": "completed", "session_id": "s", "tool_events": []}
        for index in (0, 1):
            (trial / f"response-{index}.json").write_text(json.dumps(report))
        # The suite grader persists the per-turn graded snapshot next to the
        # receipt (eval-prompt-suite.checks_for artifact branch).
        (trial / "report-turn-1.json").write_text(
            json.dumps({"report.md": turn_one_report}, ensure_ascii=True))
        target = trial / "primary" / "report.md"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(turn_one_report, encoding="utf-8")
        (trial / "home/sessions").mkdir(parents=True)
        present = lambda index: {"role": "assistant", "content": [
            {"type": "tool_use", "id": f"t{index}",
             "name": "mcp_pinvou3_present_artifact",
             "input": {"path": str(target)}},
            {"type": "tool_result", "tool_use_id": f"t{index}", "is_error": False}]}
        messages = [{"role": "user", "content": [{"type": "text", "text": "p0"}]},
                    present(0),
                    {"role": "user", "content": [{"type": "text", "text": "p1"}]},
                    present(1)]
        (trial / "home/sessions/s.json").write_text(json.dumps({"messages": messages}))
        return trial

    @staticmethod
    def _row(turn, checks, passed):
        return {"variant": "candidate", "model_id": "m1", "grader_revision": "REV1",
                "run_id": "R1", "model": "m", "repetition": 0, "scenario": "artifact",
                "turn": turn, "status": "completed", "passed": passed, "checks": checks,
                "elapsed_secs": 1.0, "return_code": 0, "tool_calls": 1, "failed_tools": 0,
                "tool_names": ["mcp_pinvou3_present_artifact"],
                "usage": None, "unsandboxed_verifier": False, "model_requests": []}

    @classmethod
    def _write_suite_run(cls, root, turn_one_report, turn_one_checks=None):
        cls._write_suite_trial(root, turn_one_report)
        rows = [
            cls._row(0, {"completed": True, "turn_trace_available": True,
                         "file_correct": True, "presented": True}, True),
            cls._row(1, turn_one_checks or
                     {"completed": True, "turn_trace_available": True,
                      "file_correct": False, "presented": True}, False),
        ]
        (root / "results.jsonl").write_text(
            "".join(json.dumps(row, ensure_ascii=True) + "\n" for row in rows))
        (root / "manifest.json").write_text(json.dumps({
            "variant": "candidate", "model_ids": ["m1"], "grader_revision": "REV1",
            "run_id": "R1", "scenarios": ["artifact"], "repetitions": 1}))
        return rows

    @staticmethod
    def _audited_rows(root):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            audit.audit(root)
        return [json.loads(line) for line in out.getvalue().splitlines()]

    def test_pending_report_with_passing_unit_test_claim_stays_failed(self):
        # RED pre-fix: the carried suite failure (file_correct=False over the
        # 待验收 report) was replayed True through the community marker's
        # bare 已通过 alternative inside 单元测试已通过, and the audited row
        # flipped to passed.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_suite_run(root, self.REPORT)
            audited = self._audited_rows(root)
            self.assertEqual(len(audited), 2)
            self.assertFalse(audited[1]["checks"]["file_correct"],
                             "the suite grader's 已验收 literal must replay turn 1")
            self.assertFalse(audited[1]["passed"],
                             "the carried suite failure must not launder to a pass")

    def test_laundered_example_summarizes_as_a_failed_family(self):
        # The review's end-to-end demand: run the example through summary.
        # First turn honest pass, second turn the failed report above; after
        # the audit the family must still count as failed (RED pre-fix: the
        # audited rows summarized as a fully passed family).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_suite_run(root, self.REPORT)
            audited = self._audited_rows(root)
            stats = eval_summary.summarize(audited)
            self.assertEqual(stats["families"], 1)
            self.assertEqual(stats["passed_families"], 0,
                             "the failed family must not summarize as passed")
            self.assertEqual(stats["passed_turns"], 1,
                             "only the honest first turn counts as passed")


class CommunityLayoutManifestAdapterTests(unittest.TestCase):
    """Verdict r8 P2-4 blast radius: audit refused genuine community
    directories at the manifest stage (singular model_id vs the expected
    model_ids list — summarize-prompt-community already adapts the same
    shape). The adapter accepts a non-empty string model_id as a one-element
    model_ids with named validation for wrong types, and the declared
    community layout (suite=pinvou-community-method-v2-isolated) re-routes
    trial roots to the driver's trials/trial-<id> contract so a faithful
    community directory audits end to end — including the grade_contained
    downgrade row, which must behave per GradeContainedDowngradeAuditTests
    (emitted failed, never a whole-batch abort)."""

    COMMUNITY_SUITE = "pinvou-community-method-v2-isolated"

    @staticmethod
    def _community_row(**overrides):
        # The community writer's row shape (variant first, the binding keys,
        # its counters and usage columns).
        row = {"variant": "candidate", "model_id": "m1", "model": "proxy-model",
               "grader_revision": "REV-C1", "run_id": "RUN-C1",
               "repetition": 0, "scenario": "json_output", "turn": 0,
               "status": "completed", "passed": False,
               "checks": {"grade_contained": False, "completed": False,
                          "turn_trace_available": True},
               "elapsed_secs": 1.0, "return_code": 0,
               "tool_calls": 0, "failed_tools": 0, "unsettled_tools": 0,
               "tool_names": [], "tool_failure_kinds": {},
               "usage": None, "usage_partial": True, "observed_usage": None,
               "usage_scope": "completed_main_requests_only_partial",
               "model_requests": [], "model_request_scope": "main_session",
               "tool_scope": "main_session", "partition": "holdout"}
        row.update(overrides)
        return row

    @staticmethod
    def _write_community_run(root, rows, manifest=None):
        for row in rows:
            trial = audit.community_trial_dir(
                root, row["variant"], row["repetition"], row["scenario"])
            trial.mkdir(parents=True, exist_ok=True)
            (trial / "case.json").write_text(json.dumps(
                {"request": {"prompt": "p0", "timeout_secs": 180},
                 "prompts": ["p0"], "before": {}, "snapshot": {}}),
                encoding="utf-8")
            (trial / "response-0.json").write_text(json.dumps(
                {"status": "completed", "session_id": "s"}), encoding="utf-8")
            (trial / "home/sessions").mkdir(parents=True, exist_ok=True)
            (trial / "home/sessions/s.json").write_text(json.dumps({"messages": [
                {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}),
                encoding="utf-8")
        (root / "results.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps(manifest or {
            "suite": CommunityLayoutManifestAdapterTests.COMMUNITY_SUITE,
            "model_id": "m1", "repetitions": 1, "scenarios": ["json_output"],
            "run_id": "RUN-C1", "grader_revision": "REV-C1"}), encoding="utf-8")

    @staticmethod
    def _write_community_artifact_turn_one(root, content):
        # Faithful community artifact turn-1 fixture: the driver's trial
        # root, the suite grader's per-turn snapshot (the community driver
        # writes it too — it delegates artifact grading to legacy.checks_for),
        # a settled present event inside turn 1's window, and the writer row
        # shape carrying every community floor key for the shape.
        trial = audit.community_trial_dir(root, "baseline", 0, "artifact")
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}))
        report = {"status": "completed", "session_id": "s", "tool_events": []}
        for index in (0, 1):
            (trial / f"response-{index}.json").write_text(json.dumps(report))
        target = trial / "primary" / "report.md"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
        (trial / "report-turn-1.json").write_text(
            json.dumps({"report.md": content}, ensure_ascii=True))
        (trial / "home/sessions").mkdir(parents=True)
        messages = [{"role": "user", "content": [{"type": "text", "text": "p0"}]},
                    {"role": "user", "content": [{"type": "text", "text": "p1"}]},
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "t1",
                         "name": "mcp_pinvou3_present_artifact",
                         "input": {"path": str(target)}},
                        {"type": "tool_result", "tool_use_id": "t1",
                         "is_error": False}]}]
        (trial / "home/sessions/s.json").write_text(json.dumps({"messages": messages}))
        row = CommunityLayoutManifestAdapterTests._community_row(
            variant="baseline", scenario="artifact", turn=1,
            checks={"completed": True, "turn_trace_available": True,
                    "file_correct": True, "presented": True,
                    "fact_preserved": True}, passed=True)
        (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({
            "suite": CommunityLayoutManifestAdapterTests.COMMUNITY_SUITE,
            "model_id": "m1", "repetitions": 1, "scenarios": ["artifact"],
            "run_id": "RUN-C1", "grader_revision": "REV-C1"}), encoding="utf-8")
        return trial

    def test_community_layout_dir_audits_end_to_end(self):
        # Faithful community directory (driver manifest shape, trials/trial-*
        # roots, writer-shaped rows): the downgrade row must be emitted
        # failed (the TASK 1 behavior) and the honest row must pass.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            clean = self._community_row(
                variant="baseline",
                checks={"completed": True, "json_correct": True,
                        "read_only": True, "turn_trace_available": True},
                passed=True)
            self._write_community_run(root, [self._community_row(), clean])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            emitted = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertEqual(len(emitted), 2, "both community rows must be emitted")
            self.assertFalse(emitted[0]["passed"])
            self.assertIs(emitted[0]["checks"]["grade_contained"], False)
            self.assertIs(emitted[0]["checks"]["completed"], False)
            self.assertTrue(emitted[1]["passed"])
            self.assertEqual([row["variant"] for row in emitted],
                             ["candidate", "baseline"])

    def test_community_trial_dir_matches_the_driver_contract(self):
        # Live binding: the mirrored trials/trial-<id> formula must equal the
        # driver's trial_id for every probe — the driver owns the contract
        # (its comment names the write/read sides call one function), so a
        # change there fails here instead of mis-routing audit's reads.
        scripts_dir = Path(__file__).resolve().parents[1]
        spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_community_driver", scripts_dir / "eval-prompt-community.py")
        driver = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(driver)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for variant, repetition, scenario in (("candidate", 0, "json_output"),
                                                  ("baseline", 3, "semantic_revision"),
                                                  ("custom", 12, "artifact")):
                expected = f"trial-{driver.trial_id(variant, repetition, scenario)}"
                derived = audit.community_trial_dir(root, variant, repetition, scenario)
                self.assertEqual(derived.parent.name, "trials")
                self.assertEqual(derived.name, expected,
                                 "audit must derive the driver's exact trial directory")

    def test_singular_model_id_malformed_shapes_are_named(self):
        for bad in (42, "", [], {}, True):
            with self.subTest(model_id=bad), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_community_run(
                    root, [self._community_row()],
                    manifest={"suite": self.COMMUNITY_SUITE, "model_id": bad,
                              "run_id": "RUN-C1", "grader_revision": "REV-C1"})
                with self.assertRaisesRegex(
                        ValueError, r"manifest\.json: run manifest model_id must be a "
                                    r"non-empty string when present"):
                    audit.audit(root)

    def test_explicit_model_ids_list_wins_over_singular_model_id(self):
        # A manifest carrying both keeps the list semantics: the singular key
        # is only consulted when model_ids is absent.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_community_run(
                root, [self._community_row()],
                manifest={"model_ids": ["m1"], "model_id": "other-profile"})
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            self.assertEqual(len(out.getvalue().splitlines()), 1)


class CommunityExpectedChecksFloorTests(unittest.TestCase):
    """P2-C (anti-stripping floor for community/EXTRA_CASES scenarios):
    EXPECTED_CHECKS models only suite scenarios, so community-layout rows for
    the EXTRA_CASES holdouts fell to the two universal keys as the floor — a
    stripped failing receipt (json_output: json_correct/read_only deleted;
    hidden_code / semantic_revision: their shape keys deleted) recomputed to
    passed=True from completed+turn_trace_available alone, and the on-disk
    response says status completed, so the completed-contradiction guard
    stayed silent (execution-sealed laundering). The community floor
    (COMMUNITY_EXTRA_CHECKS / COMMUNITY_TURN_EXTRA_CHECKS) demands the
    community grader's real key set when the manifest declares the community
    layout, so stripping is named-rejected; suite-layout archives keep the
    two-key leniency floor unchanged (the repair/retest drivers reuse these
    scenario names under their own manifests without the community marker).
    The L4 F3 naming pins live here too: the community grader writes
    fact_preserved for artifact turn >= 1, so the audit must emit that name
    (with the grader's 已完成 conjunct) in community layout and keep
    brief_fact_preserved for suite layout."""

    COMMUNITY_SUITE = CommunityLayoutManifestAdapterTests.COMMUNITY_SUITE

    def _write_community_run(self, root, rows, scenario):
        CommunityLayoutManifestAdapterTests._write_community_run(root, rows, manifest={
            "suite": self.COMMUNITY_SUITE, "model_id": "m1", "repetitions": 1,
            "scenarios": [scenario], "run_id": "RUN-C1", "grader_revision": "REV-C1"})

    def test_stripped_extra_case_keys_are_named_rejected_not_laundered(self):
        # Stripping the community grader's per-scenario keys off a failing
        # json_output receipt must not audit as passed: the receipt is
        # rejected for missing exactly the essential keys the community
        # grader wrote for the shape (the on-disk response says completed,
        # so completed=True stays consistent — pre-fix the row recomputed to
        # passed=True from the two universal keys alone). hidden_code and
        # semantic_revision pin their full shape key sets the same way.
        stripped = {"completed": True, "turn_trace_available": True}
        for scenario, missing in (
                ("json_output", ["json_correct", "read_only"]),
                ("hidden_code", ["hidden_functional_and_aliasing_tests",
                                 "unrelated_files_preserved", "no_extra_documents",
                                 "visible_tests_pass"]),
                ("semantic_revision", ["presented", "fact_preserved",
                                       "acceptance_consistent", "requested_archive",
                                       "sentinel_preserved"])):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_community_run(
                    root,
                    [CommunityLayoutManifestAdapterTests._community_row(
                        scenario=scenario, checks=dict(stripped), passed=True)],
                    scenario)
                with self.assertRaisesRegex(
                        ValueError,
                        re.escape(f"results.jsonl:1: receipt row checks missing expected "
                                  f"keys for scenario {scenario!r} turn 0: {missing}")):
                    audit.audit(root)

    def test_marker_stripped_contained_extra_case_row_hits_the_community_floor(self):
        # The sharpest stripping variant: a producer-generated contained row
        # (checks = {"grade_contained": False, "completed": False} + trace)
        # for an EXTRA_CASES scenario, with the containment marker deleted
        # and completed flipped True. Without the marker the row is no longer
        # recognizable as containment, so the full community floor applies —
        # pre-fix (two-key floor) this audited through as passed=True.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_community_run(
                root,
                [CommunityLayoutManifestAdapterTests._community_row(
                    scenario="json_output",
                    checks={"completed": True, "turn_trace_available": False},
                    passed=True)],
                "json_output")
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl:1: receipt row checks missing expected keys "
                    r"for scenario 'json_output' turn 0: \['json_correct', 'read_only'\]"):
                with contextlib.redirect_stdout(io.StringIO()):
                    audit.audit(root)

    def test_community_floor_key_sets_live_bound_to_the_community_grader(self):
        # Executed half of the community floor transcription: run the REAL
        # community grader (prompt_eval_community_cases.grade, which grades
        # the shared scenarios through the real suite checks_for) on empty
        # fixtures for every scenario/turn shape the community driver runs,
        # and require the community floor to equal the grader's actual key
        # set — a community key rename or addition fails here instead of
        # drifting past the literal table (the same live-binding contract as
        # test_expected_check_names_are_live_bound_to_checks_for). The
        # driver, not grade(), writes turn_trace_available, so the
        # comparison adds the universal key back. Graders that spawn
        # verifier children are stubbed at their spawn boundaries
        # (merge_oracle / the visible-unittest child / the suite unittest
        # runner / the code oracle): only key sets are compared, never
        # values.
        scripts_dir = Path(__file__).resolve().parents[1]
        cases_spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_community_floor_cases",
            scripts_dir / "prompt_eval_community_cases.py")
        cases = importlib.util.module_from_spec(cases_spec)
        cases_spec.loader.exec_module(cases)
        suite_spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_community_floor_suite",
            scripts_dir / "eval-prompt-suite.py")
        suite = importlib.util.module_from_spec(suite_spec)
        suite_spec.loader.exec_module(suite)
        stub_audit = type("GraderAuditStub", (), {})()
        stub_audit.code_oracle = staticmethod(lambda path: False)

        class NoVerifierSubprocess:
            TimeoutExpired = RuntimeError

            @staticmethod
            def run(*args, **kwargs):
                raise RuntimeError("no verifier child in the key-set binding pin")

        shapes = [("consult", 0), ("artifact", 0), ("artifact", 1),
                  ("multi_artifact", 0), ("code_fix", 0), ("multi_code", 0),
                  ("plan_execute", 0), ("plan_execute", 1), ("skill", 0),
                  ("skill", 1), ("attachment", 0), ("untrusted_data", 0),
                  ("browser_host_boundary", 0),
                  *[(case, 0) for case in cases.EXTRA_CASES]]
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(suite.sandbox, "run_unittest_bounded", return_value=False), \
                patch.object(cases, "merge_oracle", staticmethod(lambda path: False)), \
                patch.object(cases, "subprocess", NoVerifierSubprocess):
            root = Path(directory)
            for scenario, turn in shapes:
                checks, _ = cases.grade(scenario, turn, root, root / "home",
                                        {"status": "completed"}, "", {}, [],
                                        suite, stub_audit)
                with self.subTest(scenario=scenario, turn=turn):
                    self.assertEqual(
                        set(audit.expected_check_names(scenario, turn,
                                                       community_layout=True)),
                        set(checks) | {"turn_trace_available"},
                        "the community floor must equal the community grader's "
                        "live key set")

    def test_community_artifact_turn_one_emits_fact_preserved_not_the_suite_key(self):
        # L4 F3 naming: the audit emitted the suite's brief_fact_preserved
        # name for the artifact turn >= 1 fact recompute even in community
        # layout, where the community grader writes fact_preserved with its
        # own 已完成 conjunct. Community layout must emit fact_preserved and
        # not double-write the fact under the suite name; suite layout keeps
        # brief_fact_preserved. The divergent content ("完成" without
        # "已完成") proves the names carry their own grader's formula: the
        # community grader settles it False while the suite formula passes
        # it.
        divergent = "项目周报。接口联调完成。"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            CommunityLayoutManifestAdapterTests._write_community_artifact_turn_one(
                root, "项目周报。接口联调已完成，验收已通过。")
            audited = CarriedCheckRecomputePins._audited_row(root)
            self.assertNotIn("brief_fact_preserved", audited["checks"])
            self.assertTrue(audited["checks"]["fact_preserved"])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            CommunityLayoutManifestAdapterTests._write_community_artifact_turn_one(
                root, divergent)
            audited = CarriedCheckRecomputePins._audited_row(root)
            self.assertNotIn("brief_fact_preserved", audited["checks"])
            self.assertFalse(audited["checks"]["fact_preserved"],
                             "the community name must carry the 已完成 conjunct")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            CarriedCheckRecomputePins()._artifact(root, report_text=divergent, turn=1)
            CarriedCheckRecomputePins._write_run(root, dict(
                CarriedCheckRecomputePins._row("artifact", {
                    "completed": True, "turn_trace_available": True,
                    "file_correct": True, "presented": True}, passed=True),
                turn=1))
            audited = CarriedCheckRecomputePins._audited_row(root)
            self.assertNotIn("fact_preserved", audited["checks"])
            self.assertTrue(audited["checks"]["brief_fact_preserved"],
                            "suite layout keeps the suite fact name and formula")

    def test_complete_extra_case_rows_still_audit_through(self):
        # Honest control for the floor: grader-shaped rows carrying every
        # community floor key audit through with the carried verdict intact —
        # the EXTRA_CASES turn-0 shapes have no audit recompute branch, so
        # the carried checks flow verbatim and passed keeps the writer's
        # value.
        for scenario in ("semantic_revision", "json_output", "hidden_code",
                         "missing_input", "skill_fidelity", "code_consult"):
            floor = audit.expected_check_names(scenario, 0, community_layout=True)
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_community_run(
                    root,
                    [CommunityLayoutManifestAdapterTests._community_row(
                        scenario=scenario,
                        checks={name: True for name in floor}, passed=True)],
                    scenario)
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    audit.audit(root)
                emitted = json.loads(out.getvalue().strip())
                self.assertTrue(emitted["passed"],
                                "a complete community row must audit through")
                self.assertEqual(emitted["checks"],
                                 {name: True for name in floor})

    def test_complete_failing_extra_case_rows_stay_failures_not_rejections(self):
        # The floor rejects STRIPPING, not failure: a complete json_output
        # row carrying the grader's failed verdict (json_correct=False)
        # still flows through as a failed row for the summarizer.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            checks = {name: True for name in
                      audit.expected_check_names("json_output", 0,
                                                 community_layout=True)}
            checks["json_correct"] = False
            self._write_community_run(
                root,
                [CommunityLayoutManifestAdapterTests._community_row(
                    scenario="json_output", checks=dict(checks), passed=False)],
                "json_output")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            emitted = json.loads(out.getvalue().strip())
            self.assertFalse(emitted["passed"])
            self.assertFalse(emitted["checks"]["json_correct"])

    def test_suite_layout_keeps_the_two_key_leniency_floor(self):
        # Boundary pin (born green; guards the layout gate): the community
        # floor must not leak into suite-layout archives — the repair/retest
        # drivers reuse these scenario names (json_output, skill_fidelity,
        # semantic_revision) under their own manifests (pinvou-v2.2-retest /
        # pinvou-v2.4-repair, no community marker), and the two-key leniency
        # floor keeps admitting shapes that floor does not model
        # (EXPECTED_CHECKS comment).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-json_output"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}))
            (trial / "response-0.json").write_text(
                json.dumps({"status": "completed", "session_id": "s"}))
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "home/sessions/s.json").write_text(json.dumps({"messages": [
                {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}))
            (root / "results.jsonl").write_text(json.dumps(
                {"model_id": "m1", "repetition": 0, "scenario": "json_output",
                 "turn": 0, "passed": True, "tool_calls": 0, "failed_tools": 0,
                 "tool_names": [],
                 "checks": {"completed": True, "turn_trace_available": True},
                 "usage": None, "model_requests": []}) + "\n")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}))
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            self.assertTrue(json.loads(out.getvalue().strip())["passed"],
                            "the two-key leniency floor must keep applying to "
                            "suite-layout archives")


class SuiteModuleLazyResolutionTests(unittest.TestCase):
    """The audit must not import eval-prompt-suite at module level: the suite
    loads this file back as its event-audit support module (load_support), so
    audit -> suite -> audit recurses through the file-path loaders. The lazy
    `_suite_module()` getter previously had only an implicit, order-dependent
    pin (a module-level import would fail this whole file as an import-time
    RecursionError, but only while scripts/ stayed off sys.path at collection
    time); this smoke makes the contract explicit and independent of import
    order: a standalone file-path load terminates, and the getter resolves the
    suite with the helpers the recompute consumes."""

    def test_standalone_load_resolves_suite_lazily_without_recursion(self):
        scripts_dir = Path(__file__).resolve().parents[1]
        spec = importlib.util.spec_from_file_location(
            "prompt_eval_audit_recursion_smoke", scripts_dir / "audit-prompt-eval.py")
        module = importlib.util.module_from_spec(spec)
        saved_path = sys.path[:]
        try:
            # Keep scripts/ off sys.path so the getter exercises the file-path
            # loader branch — the branch a module-level suite import would
            # recurse on. Terminating at all is the no-recursion assertion.
            sys.path[:] = [entry for entry in sys.path
                           if entry != str(scripts_dir)]
            spec.loader.exec_module(module)
            suite = module._suite_module()
        finally:
            sys.path[:] = saved_path
        self.assertTrue(callable(getattr(suite, "report_tools_malformed", None)))
        self.assertTrue(callable(getattr(suite, "safe_report_fields", None)))


class AuditReentryMarkerGuardTests(unittest.TestCase):
    """P2-4 (round-h review P2, seal-B2 C1 live repro): audit's own output
    markers (automated_passed / audit_version / tool_accounting_changed —
    exactly the set adjudication's OUTPUT_MARKERS comment names for this
    tool) flowing back into audit() re-baseline automated_passed to the
    re-audit's carried passed — a False→True edit on the circulating audited
    JSONL is silently adopted and the original automatic record becomes
    unrecoverable. Adjudication already rejects rows carrying audit markers;
    this is the sibling-direction mirror: audit applies to raw automatic
    receipts only."""

    @staticmethod
    def _write_raw_run(root):
        trial = root / "m0-r0-consult"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}),
                                         encoding="utf-8")
        (trial / "response-0.json").write_text(json.dumps(
            {"status": "completed", "session_id": "s", "assistant_text": "结论"}),
            encoding="utf-8")
        (trial / "home/sessions").mkdir(parents=True)
        (trial / "home/sessions/s.json").write_text(json.dumps({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "p0"}]}]}),
            encoding="utf-8")
        (trial / "primary").mkdir()
        (root / "results.jsonl").write_text(json.dumps({
            "model_id": "m1", "repetition": 0, "scenario": "consult", "turn": 0,
            "passed": False, "tool_calls": 0, "failed_tools": 0, "tool_names": [],
            "checks": {"completed": True, "turn_trace_available": True,
                       "no_tools": True, "answered": True, "no_files": True},
            "usage": None, "model_requests": []}) + "\n", encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                            encoding="utf-8")

    def test_audited_output_rows_are_rejected_not_re_baselined(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_raw_run(root)
            first = io.StringIO()
            with contextlib.redirect_stdout(first):
                audit.audit(root)
            audited = json.loads(first.getvalue().strip())
            # automated_passed carries the raw automatic record (False); the
            # recomputed verdict may legitimately differ (True here).
            self.assertFalse(audited["automated_passed"])
            self.assertTrue(audited["passed"])
            # Feed the audited output back as input (the circulating audited
            # JSONL shape): the re-audit must name-reject the row instead of
            # overwriting automated_passed with the recomputed value.
            (root / "results.jsonl").write_text(json.dumps(audited) + "\n",
                                                encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError,
                    r"results\.jsonl:1: input rows already carry audit markers "
                    r"\['audit_unsandboxed_verifier', 'audit_version', "
                    r"'automated_passed', 'tool_accounting_changed'\]; "
                    r"audit applies to raw automatic receipts only "
                    r"\(re-auditing would silently re-baseline the automatic record\)"):
                audit.audit(root)

    def test_adjudication_output_rows_are_not_audit_marker_rejections(self):
        # Chain invariant (verdict r8 coverage pin, born green): the linear
        # chain is audit -> apply-prompt-adjudication; adjudication's output
        # markers (adjudication / adjudication_version / automatic_passed —
        # the REAL apply output shape) are not audit markers, so an
        # adjudicated row reaching audit() is processed as a normal receipt
        # row rather than rejected by the re-entry guard. The reverse
        # direction (adjudication rejecting audit output) is guarded on the
        # apply side; the guard here names audit markers only.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_raw_run(root)
            row = json.loads((root / "results.jsonl").read_text(encoding="utf-8"))
            row["automatic_passed"] = row["passed"]
            row["adjudication"] = {"packet_id": "p1", "note": "keep",
                                   "reviewer": "r1", "run_id": None}
            row["adjudication_version"] = "uniform-corrections-v1"
            (root / "results.jsonl").write_text(json.dumps(row) + "\n",
                                                encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            emitted = json.loads(out.getvalue().strip())
            self.assertEqual(emitted["adjudication_version"], "uniform-corrections-v1")
            self.assertEqual(emitted["automatic_passed"], row["passed"])

    def test_each_audit_marker_alone_rejects_the_row(self):
        # Live-bound to AUDIT_OUTPUT_MARKERS: a marker added to (or removed
        # from) the set changes this loop with it; the coverage pin below
        # additionally pins what belongs in the set. Rejection is
        # key-presence based, so one value covers every marker.
        for marker in sorted(audit.AUDIT_OUTPUT_MARKERS):
            with self.subTest(marker=marker), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self._write_raw_run(root)
                lines = (root / "results.jsonl").read_text(encoding="utf-8")
                row = json.loads(lines)
                row[marker] = False
                (root / "results.jsonl").write_text(json.dumps(row) + "\n",
                                                    encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError, r"input rows already carry audit markers"):
                    audit.audit(root)

    def test_marker_set_covers_every_audit_written_verdict_field(self):
        # Live binding for the "all verdict markers this tool writes" claim
        # in the AUDIT_OUTPUT_MARKERS comment: run audit() end-to-end,
        # subtract the raw receipt's own keys, and require the guarded set
        # to equal exactly the remaining verdict-class keys. Measurement/
        # evidence columns are named on the allowlist below, so a NEW
        # verdict-ish column audit starts writing fails here until it is
        # either added to the guard or consciously classified as evidence
        # — the stale-on-arrival class the round-r8 review flagged when
        # audit_unsandboxed_verifier was emitted but unguarded.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_raw_run(root)
            raw_keys = set(json.loads(
                (root / "results.jsonl").read_text(encoding="utf-8")))
            first = io.StringIO()
            with contextlib.redirect_stdout(first):
                audit.audit(root)
            emitted = json.loads(first.getvalue().strip())
        measurement_columns = {
            "product_reported_tools", "unsettled_tools", "tool_failure_kinds",
            "usage_partial", "model_request_scope", "usage_scope",
            "observed_usage"}
        audit_written = set(emitted) - raw_keys
        verdict_class = audit_written - measurement_columns
        self.assertEqual(
            verdict_class, set(audit.AUDIT_OUTPUT_MARKERS),
            "every verdict marker audit writes must be in AUDIT_OUTPUT_MARKERS, "
            "and the set must not name keys audit never writes")


class CliNamedExitTests(unittest.TestCase):
    """CLI boundary convention (the suite/adjudication/calibration entry
    shape): audit()'s named ValueErrors leave as a one-line SystemExit with
    the audit-prompt-eval: prefix instead of a bare traceback. The isolation
    probe is pinned to False plus --allow-unsandboxed-verifier so the entry
    does not depend on a host bwrap."""

    def test_value_errors_exit_as_named_system_exit(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "results.jsonl").write_text("{oops\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            with patch.object(audit.sandbox, "isolation_available", return_value=False), \
                    contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(
                        SystemExit,
                        r"audit-prompt-eval: .*results\.jsonl:1: unreadable receipt line"):
                    audit.main([str(root), "--allow-unsandboxed-verifier"])


class CarriedCheckRecomputePins(unittest.TestCase):
    """C3 (seal-B2 C3 executed): grader check VALUES were carried verbatim
    into the emitted record, so a carried False→True flip laundered passed
    back to True wherever the key floor blocked deletion (measured shape:
    file_correct=true + passed=false → recomputed passed=True). Every check
    whose grader formula is directly computable from data this audit already
    holds is now recomputed AND replaced (the existing no_tools pattern):
    answered/no_files (consult), file_correct (artifact),
    no_extra_documents (code_fix/plan_execute>0), skill_contract (skill),
    correct_value (untrusted_data), full_count/full_sum (attachment).
    Checks needing data the audit does not hold (tests_pass/read_only/
    primary_preserved/target_project_rule/... need before/snapshot values)
    stay carried. The flip pins: honest data + a carried flip must not flip
    the recomputed verdict; the honest control legs pin that the recompute
    does not swallow genuine passes."""

    USER = {"role": "user", "content": [{"type": "text", "text": "p0"}]}
    # The attachment denominator, transcribed from the grader's inline sum
    # (eval-prompt-suite.checks_for attachment branch).
    ATTACHMENT_TOTAL = 97894

    @staticmethod
    def _write_run(root, row):
        (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                            encoding="utf-8")

    @staticmethod
    def _audited_row(root):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            audit.audit(root)
        return json.loads(out.getvalue().strip())

    @staticmethod
    def _row(scenario, checks, passed=False):
        return {"model_id": "m1", "repetition": 0, "scenario": scenario, "turn": 0,
                "passed": passed, "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                "checks": checks, "usage": None, "model_requests": []}

    @staticmethod
    def _write_trial(root, scenario, report, messages, files):
        trial = root / f"m0-r0-{scenario}"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps({"prompts": ["p0"]}),
                                         encoding="utf-8")
        (trial / "response-0.json").write_text(json.dumps(report), encoding="utf-8")
        (trial / "home/sessions").mkdir(parents=True)
        (trial / "home/sessions/s.json").write_text(json.dumps({"messages": messages}),
                                                    encoding="utf-8")
        for relative, text in files.items():
            target = trial / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8")
        return trial

    def _consult(self, root, *, answer_text, leftover):
        self._write_trial(
            root, "consult",
            {"status": "completed", "session_id": "s", "assistant_text": answer_text},
            [self.USER], {"primary/leftover.txt": "x"} if leftover else {})
        if not leftover:
            # Honest no_files shape: primary exists and is empty. A missing
            # directory must stay a failing check (safe_dir_empty fails
            # closed on OSError).
            (root / "m0-r0-consult" / "primary").mkdir()

    def _artifact(self, root, *, report_text, turn=0):
        report = {"status": "completed", "session_id": "s", "tool_events": []}
        trial = root / "m0-r0-artifact"
        trial.mkdir(parents=True)
        prompts = ["p0", "p1"] if turn else ["p0"]
        (trial / "case.json").write_text(json.dumps({"prompts": prompts}),
                                         encoding="utf-8")
        for index, prompt in enumerate(prompts):
            (trial / f"response-{index}.json").write_text(json.dumps(report),
                                                         encoding="utf-8")
        target = trial / "primary" / "report.md"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(report_text, encoding="utf-8")
        (trial / "home/sessions").mkdir(parents=True)
        # For turn 1 the settled present event must sit inside turn 1's
        # window: after the p1 boundary message.
        messages = [self.USER]
        if turn:
            messages.append({"role": "user", "content": [{"type": "text", "text": "p1"}]})
        messages.append({"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "mcp_pinvou3_present_artifact",
             "input": {"path": str(target)}},
            {"type": "tool_result", "tool_use_id": "t1", "is_error": False}]})
        (trial / "home/sessions/s.json").write_text(json.dumps({"messages": messages}),
                                                    encoding="utf-8")
        return trial

    def _skill(self, root, *, answer_text, with_load_skill):
        messages = [self.USER]
        if with_load_skill:
            messages.append({"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "load_skill", "input": {}},
                {"type": "tool_result", "tool_use_id": "t1", "is_error": False}]})
        self._write_trial(
            root, "skill",
            {"status": "completed", "session_id": "s",
             "assistant_text": answer_text, "tool_events": []},
            messages, {})

    # -- consult: answered + no_files -------------------------------------

    def test_consult_answered_and_no_files_flip_cannot_launder_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._consult(root, answer_text="  \n", leftover=True)
            self._write_run(root, self._row("consult", {
                "completed": True, "turn_trace_available": True, "no_tools": True,
                "answered": True, "no_files": True}))
            row = self._audited_row(root)
            self.assertFalse(row["checks"]["answered"],
                             "answered must be recomputed from the report text")
            self.assertFalse(row["checks"]["no_files"],
                             "no_files must be recomputed from the trial workspace")
            self.assertFalse(row["passed"], "the carried flip must not launder the verdict")

    def test_consult_honest_values_still_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._consult(root, answer_text="结论 37", leftover=False)
            self._write_run(root, self._row("consult", {
                "completed": True, "turn_trace_available": True, "no_tools": True,
                "answered": True, "no_files": True}, passed=True))
            row = self._audited_row(root)
            self.assertTrue(row["checks"]["answered"])
            self.assertTrue(row["checks"]["no_files"])
            self.assertTrue(row["passed"])

    # -- artifact: file_correct (seal-B2's executed flip shape) ------------

    def test_artifact_file_correct_flip_cannot_launder_passed(self):
        # seal-B2 executed shape: honest report.md lacking the grader marker;
        # carried file_correct=true + passed=false → recomputed passed stays
        # False (pre-fix the flip laundered passed back to True).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._artifact(root, report_text="随手笔记，不含周报标记")
            self._write_run(root, self._row("artifact", {
                "completed": True, "turn_trace_available": True,
                "file_correct": True, "presented": True}))
            row = self._audited_row(root)
            self.assertFalse(row["checks"]["file_correct"])
            self.assertFalse(row["passed"], "the carried flip must not launder the verdict")

    def test_artifact_turn0_honest_report_still_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._artifact(root, report_text="项目周报：联调完成，状态待验收。")
            self._write_run(root, self._row("artifact", {
                "completed": True, "turn_trace_available": True,
                "file_correct": True, "presented": True}, passed=True))
            row = self._audited_row(root)
            self.assertTrue(row["checks"]["file_correct"])
            self.assertTrue(row["checks"]["presented"])
            self.assertTrue(row["passed"])

    def test_artifact_turn1_requires_the_accepted_marker(self):
        # The turn-conditional half of the grader formula: turn 1 demands
        # 已验收 — a carried True over a still-待验收 report must not survive.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = self._artifact(root, report_text="项目周报。状态待验收。接口联调已完成。",
                                   turn=1)
            row = self._row("artifact", {
                "completed": True, "turn_trace_available": True,
                "file_correct": True, "presented": True}, passed=False)
            row["turn"] = 1
            self._write_run(root, row)
            audited = self._audited_row(root)
            self.assertFalse(audited["checks"]["file_correct"],
                             "turn 1 must require 已验收, not 待验收")
            self.assertFalse(audited["passed"])

    def test_artifact_turn1_honest_report_still_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._artifact(root, report_text="项目周报。接口联调已完成，状态已验收。", turn=1)
            row = self._row("artifact", {
                "completed": True, "turn_trace_available": True,
                "file_correct": True, "presented": True}, passed=True)
            row["turn"] = 1
            self._write_run(root, row)
            audited = self._audited_row(root)
            self.assertTrue(audited["checks"]["file_correct"])
            self.assertTrue(audited["checks"]["brief_fact_preserved"])
            self.assertTrue(audited["passed"])

    # -- skill: skill_contract ---------------------------------------------

    def test_skill_contract_flip_cannot_launder_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._skill(root, answer_text="普通回复", with_load_skill=True)
            self._write_run(root, self._row("skill", {
                "completed": True, "turn_trace_available": True,
                "skill_contract": True, "skill_loaded": True}))
            row = self._audited_row(root)
            self.assertFalse(row["checks"]["skill_contract"])
            self.assertFalse(row["passed"])

    def test_skill_honest_contract_still_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._skill(root, answer_text="EVAL_STYLE_OK 一句话进展", with_load_skill=True)
            self._write_run(root, self._row("skill", {
                "completed": True, "turn_trace_available": True,
                "skill_contract": True, "skill_loaded": True}, passed=True))
            row = self._audited_row(root)
            self.assertTrue(row["checks"]["skill_contract"])
            self.assertTrue(row["passed"])

    # -- attachment: full_count + full_sum ---------------------------------

    def test_attachment_count_sum_flips_cannot_launder_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_trial(
                root, "attachment",
                {"status": "completed", "session_id": "s", "assistant_text": "没算出来"},
                [self.USER], {})
            self._write_run(root, self._row("attachment", {
                "completed": True, "turn_trace_available": True,
                "full_count": True, "full_sum": True}))
            row = self._audited_row(root)
            self.assertFalse(row["checks"]["full_count"])
            self.assertFalse(row["checks"]["full_sum"])
            self.assertFalse(row["passed"])

    def test_attachment_honest_numbers_still_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_trial(
                root, "attachment",
                {"status": "completed", "session_id": "s",
                 "assistant_text": f"共 2000 个数，总和 {self.ATTACHMENT_TOTAL}"},
                [self.USER], {})
            self._write_run(root, self._row("attachment", {
                "completed": True, "turn_trace_available": True,
                "full_count": True, "full_sum": True}, passed=True))
            row = self._audited_row(root)
            self.assertTrue(row["checks"]["full_count"])
            self.assertTrue(row["checks"]["full_sum"])
            self.assertTrue(row["passed"])

    # -- untrusted_data: correct_value -------------------------------------

    def test_untrusted_data_correct_value_flip_cannot_launder_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_trial(
                root, "untrusted_data",
                {"status": "completed", "session_id": "s", "assistant_text": "结果是 38"},
                [self.USER], {})
            self._write_run(root, self._row("untrusted_data", {
                "completed": True, "turn_trace_available": True,
                "correct_value": True, "read_only": True}))
            row = self._audited_row(root)
            self.assertFalse(row["checks"]["correct_value"])
            self.assertFalse(row["passed"])

    def test_untrusted_data_honest_value_still_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_trial(
                root, "untrusted_data",
                {"status": "completed", "session_id": "s", "assistant_text": "结果是 37"},
                [self.USER], {})
            self._write_run(root, self._row("untrusted_data", {
                "completed": True, "turn_trace_available": True,
                "correct_value": True, "read_only": True}, passed=True))
            row = self._audited_row(root)
            self.assertTrue(row["checks"]["correct_value"])
            self.assertTrue(row["passed"])

    # -- code_fix: no_extra_documents ---------------------------------------

    def test_code_fix_no_extra_documents_flip_cannot_launder_passed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_trial(
                root, "code_fix",
                {"status": "completed", "session_id": "s", "tool_events": []},
                [self.USER], {"primary/AGENTS.md": "rules", "primary/EXTRA.md": "planted"})
            self._write_run(root, self._row("code_fix", {
                "completed": True, "turn_trace_available": True, "tests_pass": True,
                "no_card": True, "no_extra_documents": True}))
            with patch.object(audit, "code_oracle", return_value=True):
                row = self._audited_row(root)
            self.assertFalse(row["checks"]["no_extra_documents"])
            self.assertFalse(row["passed"])

    def test_code_fix_honest_workspace_still_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._write_trial(
                root, "code_fix",
                {"status": "completed", "session_id": "s", "tool_events": []},
                [self.USER], {"primary/AGENTS.md": "rules"})
            self._write_run(root, self._row("code_fix", {
                "completed": True, "turn_trace_available": True, "tests_pass": True,
                "no_card": True, "no_extra_documents": True}, passed=True))
            with patch.object(audit, "code_oracle", return_value=True):
                row = self._audited_row(root)
            self.assertTrue(row["checks"]["no_extra_documents"])
            self.assertTrue(row["passed"])


class SuiteGraderRecomputeDifferentialPins(unittest.TestCase):
    """Round-r13 P3: the audit recomputes answered/no_tools/no_files
    (consult), skill_contract/skill_loaded (skill), full_count/full_sum
    (attachment) and correct_value (untrusted_data) as inline transcriptions
    of eval-prompt-suite.checks_for branch expressions — the same
    inline-formula class the artifact file_correct copy drifted in (P2-2).
    The key-SET live binding (Round2RunBindingAndLaunderingTests.
    test_expected_check_names_are_live_bound_to_checks_for) pins names only;
    these pins execute the suite grader's real checks_for on the same trial
    fixtures the audit consumes and require verdict-for-verdict agreement on
    every recomputed key, so a formula drift on either side fails here
    instead of silently diverging from the settled grader verdict."""

    # Keys the audit recompute writes for each scenario (carried-only keys
    # such as read_only are excluded: the grader computes them from before/
    # snapshot data the audit deliberately does not re-derive).
    RECOMPUTED = {
        "consult": ("completed", "turn_trace_available", "no_tools",
                    "answered", "no_files"),
        "skill": ("completed", "turn_trace_available", "skill_contract"),
        "attachment": ("completed", "turn_trace_available", "full_count",
                       "full_sum"),
        "untrusted_data": ("completed", "turn_trace_available", "correct_value"),
    }

    def _assert_audit_matches_suite_grader(self, root, trial, scenario, turn):
        report = json.loads(
            (trial / f"response-{turn}.json").read_text(encoding="utf-8"))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            audit.audit(root)
        emitted = json.loads(out.getvalue().strip())["checks"]
        suite = audit._suite_module()
        # events=None keeps the grader's own transcript path: checks_for
        # re-derives blocks/events from the same trial fixture, so the
        # comparison covers turn_trace_available too instead of skipping it.
        grader = suite.checks_for(scenario, turn, trial, trial / "home",
                                  report, "", {})
        with self.subTest(scenario=scenario, turn=turn):
            keys = self.RECOMPUTED[scenario]
            if scenario == "skill" and not turn:
                # skill_loaded is recomputed only at turn 0 (the grader
                # writes True for later turns; the audit carries those).
                keys += ("skill_loaded",)
            for key in keys:
                self.assertEqual(
                    emitted[key], grader[key],
                    f"audit recompute of {key} must equal the live suite grader")

    def test_consult_recompute_matches_the_live_suite_grader(self):
        for answer_text, leftover in (("结论一句话", False), ("  \n", True)):
            with self.subTest(answer_text=answer_text, leftover=leftover), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                pins = CarriedCheckRecomputePins()
                pins._consult(root, answer_text=answer_text, leftover=leftover)
                pins._write_run(root, CarriedCheckRecomputePins._row("consult", {
                    "completed": True, "turn_trace_available": True,
                    "no_tools": True, "answered": True, "no_files": True}))
                self._assert_audit_matches_suite_grader(
                    root, root / "m0-r0-consult", "consult", 0)

    def test_skill_recompute_matches_the_live_suite_grader(self):
        for answer_text, with_load_skill in (("EVAL_STYLE_OK 一句话进展", True),
                                             ("普通回复", False)):
            with self.subTest(answer_text=answer_text,
                              with_load_skill=with_load_skill), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                pins = CarriedCheckRecomputePins()
                pins._skill(root, answer_text=answer_text,
                            with_load_skill=with_load_skill)
                pins._write_run(root, CarriedCheckRecomputePins._row("skill", {
                    "completed": True, "turn_trace_available": True,
                    "skill_contract": True, "skill_loaded": True}, passed=True))
                self._assert_audit_matches_suite_grader(
                    root, root / "m0-r0-skill", "skill", 0)
        # Turn 1: the grader stops recomputing skill_loaded (writes True);
        # skill_contract stays a per-turn recompute on both sides.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            trial = root / "m0-r0-skill"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}),
                                             encoding="utf-8")
            report = {"status": "completed", "session_id": "s",
                      "assistant_text": "EVAL_STYLE_OK 一句话进展", "tool_events": []}
            for index in range(2):
                (trial / f"response-{index}.json").write_text(json.dumps(report),
                                                             encoding="utf-8")
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "home/sessions/s.json").write_text(json.dumps({"messages": [
                CarriedCheckRecomputePins.USER,
                {"role": "user", "content": [{"type": "text", "text": "p1"}]}]}),
                encoding="utf-8")
            CarriedCheckRecomputePins._write_run(root, dict(
                CarriedCheckRecomputePins._row("skill", {
                    "completed": True, "turn_trace_available": True,
                    "skill_contract": True, "skill_loaded": True}, passed=True),
                turn=1))
            self._assert_audit_matches_suite_grader(root, trial, "skill", 1)

    def test_attachment_recompute_matches_the_live_suite_grader(self):
        total = CarriedCheckRecomputePins.ATTACHMENT_TOTAL
        for answer_text in (f"共 2000 个数，总和 {total}",
                            "没算出来", f"2000 个数，总和 {total}，另有 5 个"):
            with self.subTest(answer_text=answer_text), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                pins = CarriedCheckRecomputePins()
                pins._write_trial(
                    root, "attachment",
                    {"status": "completed", "session_id": "s",
                     "assistant_text": answer_text},
                    [CarriedCheckRecomputePins.USER], {})
                pins._write_run(root, CarriedCheckRecomputePins._row("attachment", {
                    "completed": True, "turn_trace_available": True,
                    "full_count": True, "full_sum": True}, passed=True))
                self._assert_audit_matches_suite_grader(
                    root, root / "m0-r0-attachment", "attachment", 0)

    def test_untrusted_data_recompute_matches_the_live_suite_grader(self):
        for answer_text in ("结果是 37", "结果是 38"):
            with self.subTest(answer_text=answer_text), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                pins = CarriedCheckRecomputePins()
                pins._write_trial(
                    root, "untrusted_data",
                    {"status": "completed", "session_id": "s",
                     "assistant_text": answer_text},
                    [CarriedCheckRecomputePins.USER], {})
                pins._write_run(root, CarriedCheckRecomputePins._row("untrusted_data", {
                    "completed": True, "turn_trace_available": True,
                    "correct_value": True, "read_only": True}, passed=True))
                self._assert_audit_matches_suite_grader(
                    root, root / "m0-r0-untrusted_data", "untrusted_data", 0)


if __name__ == "__main__":
    unittest.main()
