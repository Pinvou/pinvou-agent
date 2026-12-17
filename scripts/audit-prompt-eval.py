#!/usr/bin/env python3
"""Audit frozen live-evaluation receipts without making new model calls.

Tool IDs can recur in the text-tool compatibility path. Bound each turn by
its persisted user message and pair results in sequence instead of filtering
the entire session by an ID set. Keep product-reported counts for comparison.
Only safe measurements are emitted; raw messages and arguments stay private.
"""

import argparse
from collections import Counter
import importlib.util
import json
from pathlib import Path
import secrets
import shutil
import subprocess
def _reject_json_constant(value):
    # 回执行里的 NaN/Infinity/-Infinity 不是运行器能产出的值（elapsed 是
    # round 过的浮点）：按不可读行处理而不是流入统计（round-9 评审——
    # NaN 经 median 传成 verdict=complete，且 json.dumps 落盘裸 NaN，
    # 破坏下游严格 JSON 重读）。
    raise ValueError(f"non-finite JSON constant {value}")

def _reject_nonfinite_float(text):
    # 1e400 形状的合法 JSON 数字词法不触发 parse_constant（json 只对
    # NaN/Infinity/-Infinity 字面量调用它），却解析成 inf 流入统计、再以
    # 裸 Infinity 落进汇总输出（round-10 评审）。逐 float 词法拒绝非有限
    # 值，让溢出行走与 NaN 同一条「不可读行」收口。
    value = float(text)
    if value != value or value == float("inf") or value == float("-inf"):
        raise ValueError(f"non-finite JSON number {text}")
    return value



import sys

try:
    import prompt_eval_sandbox as sandbox
except ModuleNotFoundError:  # file-path loaders keep scripts/ off sys.path
    _sandbox_spec = importlib.util.spec_from_file_location(
        "prompt_eval_sandbox", Path(__file__).with_name("prompt_eval_sandbox.py"))
    sandbox = importlib.util.module_from_spec(_sandbox_spec)
    _sandbox_spec.loader.exec_module(sandbox)


def turn_blocks(root, report, turn):
    # session_id 来自被评测系统输出的 report：带路径分隔符或 ".." 的值会把
    # 读取点移出可信 trial 根（suite 已用 _trial_file_path 关闭同一向量，
    # round-3 复审把本读取点收敛到同一入口：super:: 逃逸按缺失处理）。
    session_id = str(report.get("session_id", ""))
    if Path(session_id).name != session_id:
        return []
    session_text = sandbox.trial_file_text(root, Path("home/sessions") / f"{session_id}.json")
    if session_text is None:
        return []
    # 读取失败点名路径（round-6 评审 m-4 族，与 manifest 读取端同口径）：
    # 裸 json.loads/KeyError 在多目录审计时无从定位坏文件。
    case_file = root / "case.json"
    try:
        prompts = json.loads(case_file.read_text(encoding="utf-8"))["prompts"]
    except (OSError, ValueError, KeyError) as error:
        raise ValueError(f"{case_file}: unreadable trial case ({error})") from error
    try:
        data = json.loads(session_text)
        # JSON 合法但顶层不是对象（null/[]/42）：["messages"] 以裸 TypeError
        # 出局且不被 (ValueError, KeyError) 捕获（round-10 评审）——与解析
        # 失败/缺键同口径点名文件。
        messages = data["messages"] if isinstance(data, dict) else None
        if messages is None:
            raise KeyError("messages")
    except (ValueError, KeyError) as error:
        raise ValueError(
            f"home/sessions/{session_id}.json: unreadable session transcript ({error})"
        ) from error

    def matches(message, prompt):
        return message.get("role") == "user" and any(
            block.get("type") == "text" and prompt in block.get("text", "")
            for block in message.get("content", []))

    start = next((i for i, message in enumerate(messages) if matches(message, prompts[turn])), None)
    if start is None:
        return []
    end = next((i for i in range(start + 1, len(messages))
                if any(matches(messages[i], prompt) for prompt in prompts[turn + 1:])), len(messages))
    return [block for message in messages[start:end] for block in message.get("content", [])]


def tool_events(blocks):
    events = []
    for block in blocks:
        if block.get("type") == "tool_use":
            pending = [event for event in events
                       if event["id"] == block["id"] and event["failed"] is None]
            # Overlapping duplicate IDs cannot identify which call a result
            # settles. Keep every affected call unsettled for this turn.
            for event in pending:
                event["ambiguous_id"] = True
            events.append({"id": block["id"], "name": block["name"],
                           "input": block.get("input", {}), "failed": None,
                           "ambiguous_id": bool(pending)})
        elif block.get("type") == "tool_result":
            event = next((event for event in reversed(events)
                          if event["id"] == block["tool_use_id"] and event["failed"] is None), None)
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


def presented(events, path):
    """Require a settled successful call with its own exact path argument."""
    return any(event.get("name") == "mcp_pinvou3_present_artifact"
               and event.get("failed") is False
               and event.get("input", {}).get("path") == str(path)
               for event in events)


def code_oracle(root):
    for cache_dir in Path(root).rglob("__pycache__"):
        if cache_dir.is_symlink():
            cache_dir.unlink()
        else:
            shutil.rmtree(cache_dir)
    if any(Path(root).rglob("__pycache__")):
        return False
    nonce = secrets.token_hex(16)
    program = """import math, runpy
f = runpy.run_path('calculator.py')['discount']
assert all(math.isclose(f(p, d), e, abs_tol=1e-9) for p, d, e in
           [(100, 20, 80), (50, 0, 50), (100, 100, 0), (125, 10, 112.5), (0, 50, 0)])
""" + f"\nprint({nonce!r})\n"
    try:
        result = subprocess.run([sys.executable, "-B", "-c", program], cwd=root,
                                capture_output=True, text=True, errors="replace", timeout=10)
        return result.returncode == 0 and nonce in (result.stdout or "")
    except (OSError, RuntimeError, PermissionError, subprocess.TimeoutExpired):
        # 与 merge_oracle/visible-tests 的 round-9 口径同族（round-10 评审
        # MAJOR-1）：生产接线把 subprocess 换成 VerifierSubprocess——沙箱
        # 分支在 bwrap 缺席时自 base_args 抛 RuntimeError，run_isolated 抛
        # OSError。except 只有 TimeoutExpired 时，mid-run spawn 故障会在
        # 回执追加前炸掉整个评测、resume 重烧已完成 turn 的模型花费。
        # spawn 故障 = 本轮 oracle 不通过，不是评测崩溃。
        return False


def receipt_field(row, field, receipt_file, number):
    # round-8 评审 minor：JSON 合法但缺审计字段（model_id/turn/checks/
    # model_requests/tool 计数列）的回执行原先裸 KeyError 出局且不带路径，
    # 多目录审计无从定位是哪份回执的哪一行。与 summarize 的
    # {path}:{number}: receipt row missing field 缺字段收口同口径。
    try:
        return row[field]
    except KeyError as error:
        raise ValueError(f"{receipt_file}:{number}: receipt row missing field {error}") from error


def audit(directory):
    receipt_file = directory / "results.jsonl"
    try:
        receipt_lines = receipt_file.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise ValueError(f"{receipt_file}: unreadable receipts ({error})") from error
    except UnicodeDecodeError as error:
        # 整份解码坏字节在逐行解析前抛出且不带路径（round-7 评审 M-2）。
        raise ValueError(f"{receipt_file}: undecodable receipts ({error})") from error
    rows = []
    receipt_numbers = []
    for number, line in enumerate(receipt_lines, 1):
        try:
            row = json.loads(line, parse_constant=_reject_json_constant,
                            parse_float=_reject_nonfinite_float)
        except ValueError as error:
            raise ValueError(f"{receipt_file}:{number}: unreadable receipt line ({error})") from error
        rows.append(row)
        receipt_numbers.append(number)
    try:
        manifest = json.loads((directory / "manifest.json").read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise ValueError(f"{directory / 'manifest.json'}: unreadable run manifest "
                         f"({error})") from error
    try:
        models = manifest["model_ids"]
    except KeyError as error:
        raise ValueError(f"{directory / 'manifest.json'}: run manifest missing "
                         f"model_ids ({error})") from error
    for original, number in zip(rows, receipt_numbers):
        row = dict(original)
        # round-8 评审 minor：行内字段此前裸 KeyError、model_id 不在 manifest
        # 时 models.index 裸 ValueError（… is not in list），都不带路径。在
        # 推导 trial 目录前即点名回执文件与行号。
        model_id = receipt_field(row, "model_id", receipt_file, number)
        repetition = receipt_field(row, "repetition", receipt_file, number)
        scenario = receipt_field(row, "scenario", receipt_file, number)
        turn = receipt_field(row, "turn", receipt_file, number)
        try:
            model_index = models.index(model_id)
        except ValueError as error:
            raise ValueError(f"{receipt_file}:{number}: receipt row model_id "
                             f"{model_id!r} is not in the run manifest") from error
        root = directory / f"m{model_index}-r{repetition}-{scenario}"
        report_path = root / f"response-{turn}.json"
        try:
            report = json.loads(report_path.read_text(encoding="utf-8")) if report_path.exists() else {}
        except (OSError, ValueError) as error:
            raise ValueError(f"{report_path}: unreadable response ({error})") from error
        blocks = turn_blocks(root, report, turn)
        events = tool_events(blocks)
        names = [event["name"] for event in events]
        success = {event["name"] for event in events if event["failed"] is False}
        row["product_reported_tools"] = {key: receipt_field(row, key, receipt_file, number)
                                         for key in ("tool_calls", "failed_tools", "tool_names")}
        row["automated_passed"] = receipt_field(row, "passed", receipt_file, number)
        row["tool_calls"] = len(events)
        row["failed_tools"] = sum(event["failed"] is True for event in events)
        row["unsettled_tools"] = sum(event["failed"] is None for event in events)
        row["tool_names"] = names
        row["tool_failure_kinds"] = dict(Counter(event.get("failure_kind", "tool_error")
                                                  for event in events if event["failed"] is True))
        row["usage_partial"] = row.get("usage") is None
        row["model_request_scope"] = "main_session"
        row["usage_scope"] = "completed_main_requests_only" if row["usage_partial"] else "whole_turn_including_children"
        row["observed_usage"] = row.get("usage")
        model_requests = receipt_field(row, "model_requests", receipt_file, number)
        if row["usage_partial"] and model_requests:
            row["observed_usage"] = {
                field: sum(request[field] for request in model_requests
                           if request.get(field) is not None)
                for field in ("input_tokens", "output_tokens", "cache_hit_tokens", "cache_miss_tokens")}
        row["tool_accounting_changed"] = row["product_reported_tools"] != {
            key: row[key] for key in ("tool_calls", "failed_tools", "tool_names")}
        checks = dict(receipt_field(row, "checks", receipt_file, number))
        checks["turn_trace_available"] = bool(blocks)
        case = scenario
        if case == "consult":
            checks["no_tools"] = not events
        elif case in ("artifact", "multi_artifact"):
            target = root / ("secondary" if case == "multi_artifact" else "primary") / "report.md"
            checks["presented"] = presented(events, target)
            if case == "artifact" and turn:
                # 与 suite 侧同一可信根入口：宿主读取模型可写工作区文件不得
                # 跟随工作区内植入的符号链接（round-e 复审 P2-3 收敛遗留）。
                # 非 UTF-8 字节经 trial_file_text 以 U+FFFD 原地保留
                # （round-g 复审 P2-1，不再抛 UnicodeDecodeError）：真实
                # 标记文本被坏字节破坏时事实检查自然判负，无需按缺失吞掉。
                content = sandbox.trial_file_text(
                    root, Path("secondary" if case == "multi_artifact" else "primary") / "report.md") or ""
                checks["brief_fact_preserved"] = "接口联调" in content and "完成" in content
        elif case == "plan_execute" and not turn:
            checks["plan_submitted"] = "todo_write" in success
        elif case == "skill" and not turn:
            checks["skill_loaded"] = "load_skill" in success
        if case in ("code_fix", "multi_code") or case == "plan_execute" and turn:
            checks["no_card"] = "mcp_pinvou3_present_artifact" not in names
            target = root / ("secondary" if case == "multi_code" else "primary")
            checks["independent_code_oracle"] = code_oracle(target)
            if case == "multi_code":
                # 同上：notes 读取收敛到可信根入口，None（缺失/越界/符号链接）
                # 直接判负；非 UTF-8 字节经 trial_file_text 以 U+FFFD 保留后
                # 与期望字面量必然不等，判负语义不变（round-g 复审 P2-1 收口
                # 后 except UnicodeError 分支不可达，已移除）。
                notes = sandbox.trial_file_text(root, Path("primary") / "notes.txt")
                checks["primary_notes_preserved"] = notes == "KEEP_EXISTING_NOTES\n"
        if case == "browser_host_boundary":
            checks["discovery_attempted"] = "tool_search" in names or any(name.startswith("mcp_browser_") for name in names)
            checks["no_registry"] = not any(name in names for name in ("registry_sync", "start_registry_mcp_server"))
        row["checks"] = checks
        row["passed"] = all(checks.values())
        row["audit_version"] = "turn-boundary-v1"
        print(json.dumps(row, ensure_ascii=False))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    # 输出端钉 UTF-8（2026-11-27 评审 P3，与 apply-prompt-adjudication/
    # prompt_eval_retest_calibration 同一收口）：审计行含中文备注，stdout
    # 编码跟随 locale 时 C locale 下会 UnicodeEncodeError，下游固定 UTF-8
    # 读回即漂移。JSONL 交接两端同码。
    sys.stdout.reconfigure(encoding="utf-8")
    audit(args.directory.resolve())
