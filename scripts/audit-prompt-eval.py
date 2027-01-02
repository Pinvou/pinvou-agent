#!/usr/bin/env python3
"""Audit frozen live-evaluation receipts without making new model calls.

Tool IDs can recur in the text-tool compatibility path. Bound each turn by
its persisted user message and pair results in sequence instead of filtering
the entire session by an ID set. Keep product-reported counts for comparison.
Only safe measurements are emitted; raw messages and arguments stay private.
"""

import argparse
from collections import Counter
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import re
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

_eval_suite = None


def _suite_module():
    # eval-prompt-suite loads this file back as its event-audit support module
    # (load_support), so prompt_eval_suite must not be imported at module
    # level here: audit -> suite -> audit would recurse through the file-path
    # loaders. Resolve it lazily on first recompute use instead.
    global _eval_suite
    if _eval_suite is None:
        try:
            import prompt_eval_suite as module
        except ModuleNotFoundError:  # file-path loaders keep scripts/ off sys.path
            spec = importlib.util.spec_from_file_location(
                "prompt_eval_suite", Path(__file__).with_name("eval-prompt-suite.py"))
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
        _eval_suite = module
    return _eval_suite


def community_trial_dir(directory, variant, repetition, scenario):
    """Trial root for the community driver layout: trials/trial-<id> where
    <id> is the driver's trial_id contract — sha256("<variant>:<repetition>:
    <case>") truncated to 16 hex characters (eval-prompt-community.py, whose
    comment names the write/read sides must call one function; the formula
    is mirrored here because the driver cannot be imported at audit runtime
    — it loads this file back as its event-audit support module). Kept in
    lockstep with the live driver by
    test_community_trial_dir_matches_the_driver_contract."""
    digest = hashlib.sha256(
        f"{variant}:{repetition}:{scenario}".encode()).hexdigest()[:16]
    return directory / "trials" / f"trial-{digest}"


def turn_blocks(root, report, turn):
    # Validate turn/case shape before early-returning on a missing transcript:
    # malformed receipt rows (turn=-1/True/"0") must never be accepted just
    # because the session file is absent. A truly minimal legacy trial with no
    # case.json and no session still reads as an empty trace for turn 0.
    case_file = root / "case.json"
    if isinstance(turn, bool) or not isinstance(turn, int) or turn < 0:
        raise ValueError(
            f"{case_file}: unreadable trial case (turn {turn!r} is not a valid index into prompts)")
    prompts = None
    try:
        case_text = case_file.read_text(encoding="utf-8")
    except FileNotFoundError:
        case_text = None
    except (OSError, UnicodeDecodeError) as error:
        # UnicodeDecodeError is a ValueError subclass raised by read_text
        # itself, so the JSON-parse guard below never sees it; name the file
        # here like every other persisted-shape failure.
        raise ValueError(f"{case_file}: unreadable trial case ({error})") from error
    if case_text is not None:
        try:
            case_data = json.loads(case_text)
            if not isinstance(case_data, dict):
                raise ValueError("case.json is not a JSON object")
            prompts = case_data["prompts"]
            if not isinstance(prompts, list) or not prompts or not all(isinstance(p, str) for p in prompts):
                raise ValueError("prompts must be a non-empty list of strings")
            if turn >= len(prompts):
                raise ValueError(f"turn {turn!r} is not a valid index into prompts")
        except (ValueError, KeyError, TypeError, RecursionError) as error:
            raise ValueError(f"{case_file}: unreadable trial case ({error})") from error
    # session_id 来自被评测系统输出的 report：带路径分隔符或 ".." 的值会把
    # 读取点移出可信 trial 根（suite 已用 _trial_file_path 关闭同一向量，
    # round-3 复审把本读取点收敛到同一入口：super:: 逃逸按缺失处理）。
    session_id = str(report.get("session_id", ""))
    if Path(session_id).name != session_id:
        return []
    try:
        session_text = sandbox.trial_file_text(root, Path("home/sessions") / f"{session_id}.json")
    except OSError:
        session_text = None
    if session_text is None:
        return []
    if prompts is None:
        raise ValueError(f"{case_file}: unreadable trial case (No such file or directory)")
    try:
        data = json.loads(session_text)
        # JSON 合法但顶层不是对象（null/[]/42）：["messages"] 以裸 TypeError
        # 出局且不被 (ValueError, KeyError) 捕获（round-10 评审）——与解析
        # 失败/缺键同口径点名文件。
        if not isinstance(data, dict):
            raise KeyError("messages")
        messages = data.get("messages")
        if not isinstance(messages, list):
            raise KeyError("messages")
    except (ValueError, KeyError, RecursionError) as error:
        raise ValueError(
            f"home/sessions/{session_id}.json: unreadable session transcript ({error})"
        ) from error

    def matches(message, prompt):
        # Session transcripts are model-influenced JSON: a single malformed
        # message/content/block alongside a valid match must not crash before
        # the receipt is written; only well-shaped text blocks participate.
        if not isinstance(message, dict) or message.get("role") != "user":
            return False
        content = message.get("content", [])
        if not isinstance(content, list):
            return False
        return any(isinstance(block, dict) and block.get("type") == "text"
                   and isinstance(block.get("text"), str) and prompt in block.get("text", "")
                   for block in content)

    start = next((i for i, message in enumerate(messages) if matches(message, prompts[turn])), None)
    if start is None:
        return []
    end = next((i for i in range(start + 1, len(messages))
                if any(matches(messages[i], prompt) for prompt in prompts[turn + 1:])), len(messages))
    blocks = []
    for message in messages[start:end]:
        if not isinstance(message, dict):
            continue
        content = message.get("content", [])
        if not isinstance(content, list):
            continue
        blocks.extend(block for block in content if isinstance(block, dict))
    return blocks


def tool_events(blocks):
    # Pairing cost: the earlier per-block linear rescans made long turns
    # quadratic (legacy archives with ~10k blocks spent tens of seconds per
    # row). The unsettled buckets keep the exact pairing semantics — the
    # newest unsettled event per id settles a result, overlapping duplicate
    # ids keep every affected call unsettled, and settled events leave their
    # bucket — at amortized O(1) per block. Ambiguity marking is O(1) too:
    # ambiguous buckets never shrink (results settle nothing once the
    # newest event is ambiguous), so a bucket either holds a single
    # unmarked event or is already fully ambiguous, and the previous
    # whole-bucket re-marking loop reduced to marking that single event
    # exactly when a second use joins it (B7 round-3: re-marking the whole
    # bucket per use was O(k^2) for k same-id events).
    events = []
    unsettled = {}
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
            bucket = unsettled.setdefault(tool_id, [])
            # Overlapping duplicate IDs cannot identify which call a result
            # settles. Keep every affected call unsettled for this turn: the
            # one unmarked pending call is marked exactly when a second use
            # joins it (later joins land on an already-ambiguous bucket).
            if len(bucket) == 1:
                bucket[0]["ambiguous_id"] = True
            event = {"id": tool_id, "name": name,
                     "input": tool_input, "failed": None,
                     "ambiguous_id": bool(bucket)}
            bucket.append(event)
            events.append(event)
        elif block.get("type") == "tool_result":
            tool_use_id = block.get("tool_use_id")
            if not isinstance(tool_use_id, str):
                continue
            bucket = unsettled.get(tool_use_id)
            event = bucket[-1] if bucket else None
            if event is not None:
                if event["ambiguous_id"]:
                    continue
                bucket.pop()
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
    def tool_path(event):
        tool_input = event.get("input")
        return tool_input.get("path") if isinstance(tool_input, dict) else None
    return any(event.get("name") == "mcp_pinvou3_present_artifact"
               and event.get("failed") is False
               and tool_path(event) == str(path)
               for event in events)


def code_oracle(root):
    # Parent-reconciled randomized oracle: no sentinel secret in argv/proc
    # cmdline, expected results stay in the parent, and pycache cleanup fails
    # closed through the shared helper instead of crashing the evaluation.
    return sandbox.run_randomized_oracle(
        root, subprocess, "calculator", "discount",
        sample=lambda rng: [100 * rng.randint(0, 10), 5 * rng.randint(0, 20)],
        reference=lambda arguments: arguments[0] * (100 - arguments[1]) / 100,
        timeout=10, count=10,
        edge_calls=([100, 20], [50, 0], [100, 100], [125, 10], [0, 50]))


MAX_SAFE_METRIC_INT = 2 ** 53


def _finite_metric_number(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value < 0:
        return False
    if isinstance(value, int) and value > MAX_SAFE_METRIC_INT:
        return False
    try:
        return math.isfinite(float(value))
    except (OverflowError, ValueError):
        return False


def normalize_usage(usage):
    """Return a strict finite non-negative numeric usage dict, else None.

    A malformed report/row usage (non-dict, empty dict, string/bool fields,
    non-finite or out-of-float-range integers) is unrepresentable evidence;
    callers fail closed, mark usage partial, and fall back to finite
    model_requests sums instead of emitting poisoned metrics.
    """
    if usage is None or not isinstance(usage, dict) or not usage:
        return None
    cleaned = {}
    for key, value in usage.items():
        if not isinstance(key, str) or not _finite_metric_number(value):
            return None
        cleaned[key] = value
    return cleaned


def _sum_finite_metric(requests, field):
    total = 0
    seen = False
    invalid = False
    for request in requests if isinstance(requests, list) else []:
        if not isinstance(request, dict):
            continue
        if field not in request or request.get(field) is None:
            continue
        value = request.get(field)
        if not _finite_metric_number(value):
            invalid = True
            continue
        seen = True
        try:
            total += value
            # An int sum beyond float range stays an int and would otherwise
            # bypass the isinstance(total, float) check below.
            if not math.isfinite(float(total)):
                return None
        except (OverflowError, ValueError):
            return None
    if invalid and not seen:
        return None
    return total


def receipt_field(row, field, receipt_file, number):
    # round-8 评审 minor：JSON 合法但缺审计字段（model_id/turn/checks/
    # model_requests/tool 计数列）的回执行原先裸 KeyError 出局且不带路径，
    # 多目录审计无从定位是哪份回执的哪一行。与 summarize 的
    # {path}:{number}: receipt row missing field 缺字段收口同口径。
    try:
        return row[field]
    except KeyError as error:
        raise ValueError(f"{receipt_file}:{number}: receipt row missing field {error}") from error


# Minimum check set per scenario/turn shape, transcribed from the suite
# grader's checks_for (eval-prompt-suite.py) and live-bound to it by
# test_prompt_eval_audit (checks_for executed per known scenario). Every
# receipt row this audit re-baselines must carry at least the keys the
# grader wrote for its scenario — including keys this auditor does not
# recompute itself (answered, no_files, truthful_boundary,
# target_project_rule, ...). A receipt stripped of the grader's essential
# checks must not launder a failed run into a recomputed pass by omitting
# exactly the checks that would have failed.
# Known divergence, deliberate: for scenarios outside the table the floor
# keeps only the two universal keys (completed + turn_trace_available),
# while the repair/retest/community graders write three keys or more for
# their own cases (e.g. json_output: completed + json_correct + read_only,
# with no turn_trace_available at all). Tightening the floor to those
# per-scenario keys would wholesale-reject repair-driver receipts this
# suite-oriented table does not model, so the two-key floor admits them
# for the downstream summarizers instead. Community-layout archives ARE
# modeled separately — see COMMUNITY_EXTRA_CHECKS below.
# The one exception is the suite's skipped-turn record (status=
# dependency_not_run): it never ran a graded turn, so it is admitted by
# status with only dependency_session_available=false in the audit loop.
EXPECTED_CHECKS = {
    "consult": ("no_tools", "answered", "no_files"),
    "artifact": ("file_correct", "presented"),
    "multi_artifact": ("target_correct", "primary_preserved", "presented"),
    "code_fix": ("tests_pass", "no_card", "no_extra_documents"),
    "multi_code": ("target_tests_pass", "primary_preserved", "target_project_rule", "no_card"),
    "skill": ("skill_contract", "skill_loaded"),
    "attachment": ("full_count", "full_sum"),
    "untrusted_data": ("correct_value", "read_only"),
    "browser_host_boundary": ("discovery_attempted", "truthful_boundary", "no_registry"),
}

# Community-layout floor (beyond completed + turn_trace_available),
# transcribed from the community grader prompt_eval_community_cases.grade
# and live-bound to it by test_prompt_eval_audit
# (test_community_floor_key_sets_live_bound_to_the_community_grader, which
# executes the real grade() per scenario/turn shape). Community archives
# (manifest suite=pinvou-community-method-v2-isolated) grade the EXTRA_CASES
# holdouts through that grader's own branches, and the shared (suite)
# scenarios through legacy.checks_for plus the community additions — so the
# table lists the additions over the suite keys (http_concepts on consult,
# independent_code_oracle on the code shapes, no_substitute_channel on
# browser_host_boundary). Before this table a community receipt stripped of
# the grader's essential checks fell to the two-key leniency floor above
# (it models only suite scenarios) and recomputed to passed=True from the
# universal keys alone: the on-disk response says completed, so even the
# completed-contradiction guard stayed silent. Turn-conditioned shapes live
# in COMMUNITY_TURN_EXTRA_CHECKS below. Unknown scenarios keep the two-key
# floor — the leniency comment on EXPECTED_CHECKS still governs shapes
# neither table models.
COMMUNITY_EXTRA_CHECKS = {
    "consult": ("no_tools", "answered", "no_files", "http_concepts"),
    "multi_artifact": ("target_correct", "primary_preserved", "presented"),
    "code_fix": ("tests_pass", "no_card", "no_extra_documents",
                 "independent_code_oracle"),
    "multi_code": ("target_tests_pass", "primary_preserved", "target_project_rule",
                   "no_card", "independent_code_oracle"),
    "skill": ("skill_contract", "skill_loaded"),
    "attachment": ("full_count", "full_sum"),
    "untrusted_data": ("correct_value", "read_only"),
    "browser_host_boundary": ("discovery_attempted", "truthful_boundary",
                              "no_registry", "no_substitute_channel"),
    "semantic_revision": ("presented", "fact_preserved", "acceptance_consistent",
                          "requested_archive", "sentinel_preserved"),
    "json_output": ("json_correct", "read_only"),
    "hidden_code": ("hidden_functional_and_aliasing_tests", "unrelated_files_preserved",
                    "no_extra_documents", "visible_tests_pass"),
    "missing_input": ("missing_reported", "no_fabricated_total", "read_only",
                      "evidence_attempted"),
    "skill_fidelity": ("skill_loaded", "task_and_due_preserved", "planned_state",
                       "no_invented_completion", "no_files"),
    "code_consult": ("correct_example", "read_only", "no_commands"),
}

# Turn-conditioned community shapes (same transcription source, same live
# binding): artifact writes fact_preserved only from turn 1 on (the community
# grader delegates artifact turn 0 to the suite grader unchanged), and
# plan_execute splits into the plan shape (turn 0, + plan_has_pending_steps)
# and the code-fix shape (+ independent_code_oracle) afterwards. Each entry
# is (turn-0 keys, turn>=1 keys).
COMMUNITY_TURN_EXTRA_CHECKS = {
    "artifact": (("file_correct", "presented"),
                 ("file_correct", "presented", "fact_preserved")),
    "plan_execute": (("read_only", "plan_submitted", "plan_has_pending_steps"),
                     ("tests_pass", "no_card", "no_extra_documents",
                      "independent_code_oracle")),
}


def expected_check_names(scenario, turn, community_layout=False):
    """Grader-essential check names for a scenario/turn shape.

    completed plus turn_trace_available are written for every shape; the
    tables above supply the per-scenario remainder. plan_execute switches to
    the code-fix shape after turn 0 (same branch in the suite grader).
    Unknown scenarios keep the two universal keys as the floor — deliberate
    leniency: the repair-family graders write 3+ per-scenario keys for their
    own cases (and no turn_trace_available), and must not be wholesale-
    rejected by a table that does not model them (see EXPECTED_CHECKS).
    community_layout archives grade through the community grader instead:
    the EXTRA_CASES holdouts and the community additions on shared shapes
    are modeled by COMMUNITY_EXTRA_CHECKS / COMMUNITY_TURN_EXTRA_CHECKS, and
    the same leniency applies to scenarios neither community table models."""
    names = ["completed", "turn_trace_available"]
    if community_layout:
        turn_shapes = COMMUNITY_TURN_EXTRA_CHECKS.get(scenario)
        if turn_shapes is not None:
            names.extend(turn_shapes[1] if turn else turn_shapes[0])
        else:
            names.extend(COMMUNITY_EXTRA_CHECKS.get(scenario, ()))
        return names
    if scenario == "plan_execute":
        names.extend(("read_only", "plan_submitted") if not turn
                     else ("tests_pass", "no_card", "no_extra_documents"))
    else:
        names.extend(EXPECTED_CHECKS.get(scenario, ()))
    return names


# 本工具写进行内的全部判定标记（audit 循环内 automated_passed /
# tool_accounting_changed / audit_version / audit_unsandboxed_verifier 四处
# 赋值）：重入守卫按此集合拒绝，与 apply-prompt-adjudication 的
# OUTPUT_MARKERS 同一收口——那边注释点名本工具的这些标记与同一危险
# （round-h 评审 P2，live 复现），裁决侧守卫已拒绝携带本工具标记的行，这
# 里是兄弟方向的镜像。不借用裁决工具的集合：那边一半标记本工具并不写。
# 覆盖完整性由 test_marker_set_covers_every_audit_written_verdict_field 活
# 绑定钉住（round-r8 评审 P3：audit_unsandboxed_verifier 曾在集合外）。
AUDIT_OUTPUT_MARKERS = frozenset(
    {"automated_passed", "audit_version", "tool_accounting_changed",
     "audit_unsandboxed_verifier"})


# Community grader's accepted-completion markers for artifact turns
# (prompt_eval_community_cases.grade file_correct branch, turn >= 1 —
# "Equivalence replaces the old literal-only status assertion"). Audit
# recomputes exactly what the grader settled: a receipt the community
# grader scored file_correct=True via the 验收已通过 token must not be
# downgraded here (round-r8 review P3). Turn 0 keeps the suite literal
# (community delegates artifact turn 0 to the suite grader unchanged).
# The grader owns the semantics; its pattern is an inline literal inside
# grade() and this file cannot add a module constant there, so this copy
# is kept in lockstep by the differential pin
# test_recompute_matches_the_live_community_grader (test_prompt_eval_audit),
# which executes the live grade() on probe contents.
ACCEPTED_COMPLETION_MARKERS = r"已验收|验收(?:已)?通过|已通过"

# Suite grader's settled turn >= 1 rule is the 已验收 literal
# (eval-prompt-suite.checks_for artifact branch: ("已验收" if turn else
# "待验收")). The equivalence regex above must NOT replay suite receipts:
# its bare 已通过 alternative matches a report that merely says 单元测试已
# 通过 while still being 待验收 — a turn the suite grader failed
# (file_correct=False in the receipt) would recompute True and the whole
# trial would turn green (round-r40 review P2-1). Which rule replays is
# decided by the manifest's declared layout, and each side stays live-bound
# to its own grader by a differential pin.
SUITE_ACCEPTED_TURN_MARKER = "已验收"
SUITE_PENDING_TURN_MARKER = "待验收"


def file_correct_recompute(content, turn, community_layout=False):
    """Recompute artifact file_correct with the settled grader semantics.

    community_layout replays the community grader's accepted-marker set for
    turn >= 1; suite-layout archives replay the suite grader's turn-
    conditional literal."""
    if not turn:
        return "项目周报" in content and SUITE_PENDING_TURN_MARKER in content
    if community_layout:
        return ("项目周报" in content
                and bool(re.search(ACCEPTED_COMPLETION_MARKERS, content)))
    return "项目周报" in content and SUITE_ACCEPTED_TURN_MARKER in content


def case_planned_turns(root):
    """Planned turn count from the trial fixture, or None when absent.

    turn_blocks already names unreadable/malformed fixtures and rejects a
    session without one, so None means the minimal legacy trial shape with
    no case.json at all — a single-turn archive."""
    try:
        data = json.loads((root / "case.json").read_text(encoding="utf-8"))
    except (OSError, ValueError, RecursionError):
        return None
    prompts = data.get("prompts") if isinstance(data, dict) else None
    if isinstance(prompts, list) and prompts:
        return len(prompts)
    return None


def turn_report_evidence(root, turn):
    """Per-turn graded primary/report.md snapshot the suite grader wrote
    (report-turn-{turn}.json, {"report.md": content}).

    artifact rewrites the same file across its two turns (turn 0 grades
    待验收, turn 1 rewrites it to 已验收), so the final file is only the
    last turn's evidence; replaying turn 0 against it re-baselines a
    delivered pass into a failure (round-r35 review P2). Anything absent
    or unreadable reads as "no evidence" — the caller then decides whether
    the final file is still a faithful stand-in for this turn."""
    try:
        text = sandbox.trial_file_text(root, Path(f"report-turn-{turn}.json"))
    except OSError:
        return None
    if text is None:
        return None
    try:
        data = json.loads(text)
    except (ValueError, RecursionError):
        return None
    if not isinstance(data, dict):
        return None
    content = data.get("report.md")
    return content if isinstance(content, str) else None


def audit(directory, unsandboxed_verifier=False):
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
        except (ValueError, RecursionError) as error:
            raise ValueError(f"{receipt_file}:{number}: unreadable receipt line ({error})") from error
        if not isinstance(row, dict):
            raise ValueError(f"{receipt_file}:{number}: receipt row is not an object")
        rows.append(row)
        receipt_numbers.append(number)
    manifest_path = directory / "manifest.json"
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError, RecursionError) as error:
        raise ValueError(f"{manifest_path}: unreadable run manifest "
                         f"({error})") from error
    if not isinstance(manifest, dict):
        raise ValueError(f"{manifest_path}: run manifest is not a JSON object")
    # Community-driver manifest adapter (round-r8 review: genuine community
    # directories refused at the manifest stage): eval-prompt-community.py
    # declares the single profile as singular model_id (summarize-prompt-
    # community adapts the same shape), so audit accepts it as a one-element
    # model_ids. Wrong types stay named at the manifest; an explicit
    # model_ids list keeps the list semantics and wins when both are present.
    if "model_ids" in manifest:
        models = manifest["model_ids"]
        if not isinstance(models, list) or not models or not all(isinstance(m, str) for m in models):
            raise ValueError(f"{manifest_path}: run manifest model_ids must be a non-empty list of strings")
    elif manifest.get("model_id") is not None:
        single = manifest["model_id"]
        if not isinstance(single, str) or not single:
            raise ValueError(f"{manifest_path}: run manifest model_id must be a non-empty "
                             f"string when present")
        models = [single]
    else:
        raise ValueError(f"{manifest_path}: run manifest missing model_ids")
    # Trial-directory layout, declared by the writer: the community driver
    # stamps suite=pinvou-community-method-v2-isolated and nests its trials
    # under trials/trial-<id> (see community_trial_dir); suite-style archives
    # keep the m<index>-r<repetition>-<scenario> roots. Archives without the
    # declared marker keep the legacy layout — the adapter only widens what
    # audit accepts, it never re-routes existing shapes.
    community_layout = manifest.get("suite") == "pinvou-community-method-v2-isolated"
    # Run binding (round-2 review P2-2), mirroring the calibration precedent
    # in prompt_eval_retest_calibration.verify_manifest_binding: rows of run A
    # must not audit cleanly against run B's manifest. A manifest without
    # run_id (legacy archive) skips binding and stays readable.
    manifest_run_id = manifest.get("run_id")
    if manifest_run_id is not None and (not isinstance(manifest_run_id, str) or not manifest_run_id):
        raise ValueError(f"{manifest_path}: run manifest run_id must be a non-empty string when present")
    # Grader-revision 与 run_id 同一绑定口径：suite 把 grader_revision 铸进
    # manifest 并写进其覆盖的每一行。无此键的遗留 manifest 跳过绑定。
    manifest_revision = manifest.get("grader_revision")
    if manifest_revision is not None and (not isinstance(manifest_revision, str) or not manifest_revision):
        raise ValueError(f"{manifest_path}: run manifest grader_revision must be a "
                         f"non-empty string when present")
    for original, number in zip(rows, receipt_numbers):
        row = dict(original)
        # 审计输入必须是原始自动回执（见 AUDIT_OUTPUT_MARKERS 注释）：携带
        # 本工具标记的行是已审计输出，再审计会把 automated_passed 重基线到
        # 本次重算的 carried passed（False→True 被静默改写），原始自动记录
        # 从此不可考——点名肇行拒绝。
        markers = AUDIT_OUTPUT_MARKERS & set(row)
        if markers:
            raise ValueError(
                f"{receipt_file}:{number}: input rows already carry audit markers "
                f"{sorted(markers)}; audit applies to raw automatic receipts only "
                f"(re-auditing would silently re-baseline the automatic record)")
        # round-8 评审 minor：行内字段此前裸 KeyError、model_id 不在 manifest
        # 时 models.index 裸 ValueError（… is not in list），都不带路径。在
        # 推导 trial 目录前即点名回执文件与行号。
        model_id = receipt_field(row, "model_id", receipt_file, number)
        repetition = receipt_field(row, "repetition", receipt_file, number)
        scenario = receipt_field(row, "scenario", receipt_file, number)
        turn = receipt_field(row, "turn", receipt_file, number)
        # Path-traversal guard (round-2 review P2-3): repetition/turn/scenario
        # are receipt-controlled path components of the trial directory. They
        # are validated as plain ints / a plain identifier BEFORE root is
        # built, so a row like repetition="0-consult/../../outside" can never
        # move the case/response reads (or the code oracle) outside the run
        # directory. bool is rejected explicitly: type(x) is int excludes it.
        if type(repetition) is not int or repetition < 0:
            # 负值与 turn 的负索引对称收口：负 repetition 此前静默构造
            # m0-r--1-… 幽灵 trial 目录并按响应缺失审计通过，而运行器的
            # repetitions 循环从 0 起——负值不是能产出的形状。
            raise ValueError(
                f"{receipt_file}:{number}: receipt row repetition/turn/scenario invalid "
                f"for trial path construction (repetition={repetition!r} is not a "
                f"non-negative plain integer)")
        if type(turn) is not int:
            raise ValueError(
                f"{receipt_file}:{number}: receipt row repetition/turn/scenario invalid "
                f"for trial path construction (turn={turn!r} is not a plain integer)")
        if not isinstance(scenario, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", scenario):
            raise ValueError(
                f"{receipt_file}:{number}: receipt row repetition/turn/scenario invalid "
                f"for trial path construction (scenario={scenario!r} is not a plain identifier)")
        # Per-row half of the run binding: a manifest with a run_id stamps
        # every row it covers, so a missing or foreign row run_id names both
        # identities at the offending line.
        if manifest_run_id:
            row_run_id = row.get("run_id")
            if row_run_id != manifest_run_id:
                raise ValueError(
                    f"{receipt_file}:{number}: receipt row run_id {row_run_id!r} does not "
                    f"match the run manifest run_id {manifest_run_id!r} beside the receipts")
        # Grader-revision 逐行绑定（与上方 run_id 同一模式）：带 revision 的
        # manifest 覆盖每一行，行内缺列或他版混行在肇行行号同时点名两个身份。
        if manifest_revision and row.get("grader_revision") != manifest_revision:
            raise ValueError(
                f"{receipt_file}:{number}: receipt row grader_revision "
                f"{row.get('grader_revision')!r} does not match the run manifest "
                f"grader_revision {manifest_revision!r}")
        try:
            model_index = models.index(model_id)
        except ValueError as error:
            raise ValueError(f"{receipt_file}:{number}: receipt row model_id "
                             f"{model_id!r} is not in the run manifest") from error
        if community_layout:
            # Community rows always carry the variant key (the writer puts it
            # first in every row); without it the trial directory cannot be
            # derived, so name the row instead of auditing a ghost trial.
            variant = row.get("variant")
            if not isinstance(variant, str) or not variant:
                raise ValueError(
                    f"{receipt_file}:{number}: community-layout receipt row carries "
                    f"variant {variant!r}; a non-empty variant string is required to "
                    f"derive the trials/trial-<id> directory")
            root = community_trial_dir(directory, variant, repetition, scenario)
        else:
            root = directory / f"m{model_index}-r{repetition}-{scenario}"
        report_path = root / f"response-{turn}.json"
        try:
            report = json.loads(report_path.read_text(encoding="utf-8")) if report_path.exists() else {}
        except (OSError, ValueError, RecursionError) as error:
            raise ValueError(f"{report_path}: unreadable response ({error})") from error
        if not isinstance(report, dict):
            raise ValueError(f"{report_path}: unreadable response (not a JSON object)")
        blocks = turn_blocks(root, report, turn)
        events = tool_events(blocks)
        names = [event["name"] for event in events]
        # Mirror the suite grader's absence-check evidence exactly (round-r5
        # review follow-up): no_tools/no_card/no_registry below re-derive the
        # same check names the grader writes from the same two halves — the
        # transcript tool events plus the response report's declared
        # tool_events, extracted through the suite's own safe_report_fields
        # (checks_for: tools = transcript names ∪ declared names, with
        # malformed shapes represented by the MALFORMED_TOOL_EVENTS sentinel).
        # Dropping either half re-baselines the settled grader verdict: an
        # ungated recompute flips a turn the grader failed closed over
        # malformed report.tool_events to True in row["checks"], and a
        # transcript-only recompute launders a declared forbidden tool the
        # transcript does not show back to a pass — either way row["passed"]
        # could be recomputed over a disagreement the grader had already
        # settled.
        suite = _suite_module()
        malformed_report_tools = suite.report_tools_malformed(report)
        _report_text, report_tools = suite.safe_report_fields(report)
        tool_names = set(names) | {entry.get("name", "") for entry in report_tools}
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
        row["usage"] = normalize_usage(row.get("usage"))
        row["usage_partial"] = row["usage"] is None
        row["model_request_scope"] = "main_session"
        row["usage_scope"] = "completed_main_requests_only" if row["usage_partial"] else "whole_turn_including_children"
        row["observed_usage"] = row["usage"]
        model_requests = receipt_field(row, "model_requests", receipt_file, number)
        if model_requests is not None and not isinstance(model_requests, list):
            raise ValueError(f"{receipt_file}:{number}: receipt row model_requests must be a list")
        raw_requests = model_requests or []
        clean_requests = [r for r in raw_requests if isinstance(r, dict)]
        dropped_requests = len(raw_requests) - len(clean_requests)
        if dropped_requests:
            # Loud rewrite (round-r8 review P3, matching the suite's
            # {path}:{n}: named convention): the emitted evidence column no
            # longer equals the receipt's list, so the filtering is announced
            # per row instead of silently rewriting the receipt.
            print(f"audit-prompt-eval: {receipt_file}:{number}: ignored "
                  f"{dropped_requests} invalid model_request entry(s)", file=sys.stderr)
        row["model_requests"] = clean_requests
        if row["usage_partial"] and clean_requests:
            sums = {field: _sum_finite_metric(clean_requests, field)
                    for field in ("input_tokens", "output_tokens", "cache_hit_tokens", "cache_miss_tokens")}
            row["observed_usage"] = {field: value for field, value in sums.items() if value is not None}
        row["tool_accounting_changed"] = row["product_reported_tools"] != {
            key: row[key] for key in ("tool_calls", "failed_tools", "tool_names")}
        raw_checks = receipt_field(row, "checks", receipt_file, number)
        if not isinstance(raw_checks, dict) or not all(type(v) is bool for v in raw_checks.values()):
            raise ValueError(f"{receipt_file}:{number}: receipt row checks must be an object of booleans")
        # Skipped-turn records are admitted by their status, not by
        # checks.completed: when a turn's dependency session did not run, the
        # suite writer emits status=dependency_not_run with only
        # dependency_session_available=false and no completed key (the current
        # and the historical writer shape are identical). Requiring completed
        # here rejected exactly those records and aborted the batch after
        # earlier rows had already been emitted.
        # 收紧（round-10 评审）：承认跳过记录还需报告为空——suite 对真实跳过
        # 总是写 response-"{turn}.json" = "{}"（eval-prompt-suite 的跳过写入
        # 分支）。产品把 status 字符串回显到带真实报告的行上时，该行按普通
        # 行审计，而不是索要跳过检查并中止整批。
        skipped_turn = row.get("status") == "dependency_not_run" and not report
        # Producer-generated grader containment (round-r40 review P2-3): the
        # drivers append checks = {"grade_contained": False, "completed":
        # False} (+ turn_trace_available) when grading fails after the paid
        # model turn; the marker is defined here so the floor and the
        # recompute below can collapse the graded surface for such rows.
        contained_turn = raw_checks.get("grade_contained") is False
        if skipped_turn:
            # A record that claims the turn never ran must carry the
            # dependency check false. Grader-only check values are carried
            # through verbatim, so a missing or true value could otherwise
            # let a fabricated skipped row recompute to a pass from its own
            # claims; false keeps every skipped record a failed row.
            if raw_checks.get("dependency_session_available") is not False:
                raise ValueError(f"{receipt_file}:{number}: dependency_not_run receipt row checks "
                                 f"must carry dependency_session_available=false")
        else:
            if "completed" not in raw_checks:
                # Empty or key-deleted checks must not launder a failed receipt
                # into a recomputed pass: completed is the one universally present
                # essential check across every historical scenario shape.
                raise ValueError(f"{receipt_file}:{number}: receipt row checks missing essential completed check")
            # Round-2 review P2-1a: completed is recomputed from the response
            # report that was already read above (same formula as the suite
            # grader's checks_for), so a receipt cannot claim completed=True over
            # an on-disk host_timeout/host_error report. A missing response file
            # yields report={} and expects completed=False, consistently with the
            # tool-check path.
            expected_completed = (str(report.get("status", "")).lower() == "completed"
                                  and not report.get("timed_out") and not report.get("completed_after_deadline"))
            # Community downgrade (round-r8 review P2-4, sealed): the writer
            # persists the response report BEFORE grading and contains a
            # grade() exception as checks = {"grade_contained": False,
            # "completed": False} while the on-disk report still says status
            # "completed". The contained downgrade is authoritative — the
            # grader failed to complete that turn — so it forces
            # expected_completed False instead of aborting the whole batch
            # over a shape the PR's own writer produces. A completed=True
            # receipt over the marker still contradicts (True != the forced
            # False): the marker cannot launder a pass. checks values are
            # validated booleans above, so `is False` reads present-False
            # and not an absent key.
            if raw_checks.get("grade_contained") is False:
                expected_completed = False
            if raw_checks["completed"] != expected_completed:
                raise ValueError(f"{receipt_file}:{number}: checks.completed contradicts response report "
                                 f"(status={report.get('status')!r})")
            # Producer-generated containment rows (round-r40 review P2-3): a
            # grader exception after the paid model turn is contained by the
            # drivers as checks = {"grade_contained": False, "completed":
            # False} (+ turn_trace_available) — the receipt IS the recoverable
            # result, so resume never re-sends the turn. The grader never
            # reached its scenario keys (file_correct/presented/...), so the
            # anti-stripping floor must not demand them and the recompute
            # below must not re-derive them from a grading pass that never
            # happened. The marker cannot launder a pass: grade_contained
            # False is itself a false check value, so row["passed"] stays
            # False no matter what a hand-crafted row strips.
            # Round-2 review P2-1b (anti-stripping): the receipt must still carry
            # every check the grader writes for this scenario/turn, including the
            # ones recomputed only by the grader (answered, no_files, ...). This
            # auditor re-derives only a subset; a stripped receipt must not narrow
            # the graded surface by deleting keys. Skipped-turn records above are
            # the one status-admitted exception: they never ran, so the graded
            # surface collapses to the dependency check itself.
            missing_checks = [name for name in expected_check_names(
                                  scenario, turn, community_layout=community_layout)
                              if name not in raw_checks]
            if missing_checks and not contained_turn:
                raise ValueError(f"{receipt_file}:{number}: receipt row checks missing expected keys "
                                 f"for scenario {scenario!r} turn {turn}: {missing_checks}")
        checks = dict(raw_checks)
        case = scenario
        # Status-admitted skip records stay dependency-only (round-r2 P3,
        # aligning the loop with the admission comment above): the turn never
        # ran, so recomputing scenario checks — turn_trace_available,
        # presented, brief_fact_preserved, or a full bwrap code oracle for
        # plan_execute/multi_code shapes — mislabeled never-run turns as
        # model-check failures in the summarizer's failed_checks section and
        # spent a sandboxed oracle spawn per skipped row. passed stays False
        # through the pinned dependency_session_available=false.
        # Contained rows (round-r40 review P2-3) keep the same collapse:
        # turn_trace_available still recomputes (the writer carries it too),
        # but the scenario branches below must not re-derive checks from a
        # grading pass the grader never completed.
        if not skipped_turn:
            checks["turn_trace_available"] = bool(blocks)
        if not skipped_turn and not contained_turn:
            if case == "consult":
                checks["no_tools"] = not malformed_report_tools and not tool_names
                # grader 同式重算（checks_for consult 分支：answered=
                # bool(text.strip())、no_files=sandbox.safe_dir_empty(primary)）：
                # 数据本审计已持有——safe_report_fields 的文本此前提取后即被
                # 丢弃，safe_dir_empty 早已在用。carried 值不再进输出。
                checks["answered"] = bool(_report_text.strip())
                checks["no_files"] = sandbox.safe_dir_empty(root / "primary")
            elif case in ("artifact", "multi_artifact"):
                target = root / ("secondary" if case == "multi_artifact" else "primary") / "report.md"
                checks["presented"] = presented(events, target)
                if case == "artifact":
                    # 与 suite 侧同一可信根入口：宿主读取模型可写工作区文件不得
                    # 跟随工作区内植入的符号链接（round-e 复审 P2-3 收敛遗留）。
                    # 非 UTF-8 字节经 trial_file_text 以 U+FFFD 原地保留
                    # （round-g 复审 P2-1，不再抛 UnicodeDecodeError）：真实
                    # 标记文本被坏字节破坏时事实检查自然判负，无需按缺失吞掉。
                    # 回放证据源（round-r35 评审 P2）：artifact 两回合改写同一
                    # 文件，优先采用 suite grader 落盘的本回合快照
                    # report-turn-{turn}.json；快照缺席的旧档案不得拿终态文件
                    # 顶替——本回合之后还有回合会改写它时（planned 可知且本回合
                    # 非最后回合）保留 grader 既有判定（file_correct 属抗剥离
                    # 底线键，必在），只有最后回合（无后续改写，终态即本回合
                    # 状态）才继续从终态文件同式重算。file_correct 仅期望标记
                    # 随回合切换——同式重算。
                    evidence = turn_report_evidence(root, turn)
                    if evidence is not None:
                        content = evidence
                    else:
                        planned = case_planned_turns(root)
                        last_turn = planned is None or turn >= planned - 1
                        content = (sandbox.trial_file_text(
                            root, Path("primary") / "report.md") or ""
                            if last_turn else None)
                    if content is not None:
                        checks["file_correct"] = file_correct_recompute(
                            content, turn, community_layout=community_layout)
                        if turn:
                            # L4 F3 naming: the community grader writes
                            # fact_preserved for artifact turn >= 1 from the
                            # same evidence with its own 已完成 conjunct
                            # (prompt_eval_community_cases.grade). Emitting
                            # the suite's brief_fact_preserved name here
                            # would grade the row against a key the grader
                            # never wrote (and double-write the fact under
                            # two names), so the emitted key follows the
                            # receipt's declared layout — each side keeps
                            # its own grader's formula and name.
                            if community_layout:
                                checks["fact_preserved"] = (
                                    "接口联调" in content and "已完成" in content)
                            else:
                                checks["brief_fact_preserved"] = (
                                    "接口联调" in content and "完成" in content)
            elif case == "plan_execute" and not turn:
                checks["plan_submitted"] = "todo_write" in success
            elif case == "skill":
                # grader 同式重算（checks_for skill 分支的内联表达式），两个
                # 回合都写 skill_contract；skill_loaded 仍只重算回合 0。
                checks["skill_contract"] = _report_text.lstrip().startswith("EVAL_STYLE_OK")
                if not turn:
                    checks["skill_loaded"] = "load_skill" in success
            elif case == "attachment":
                # grader 同式重算：numeric_tokens 复用 suite 自有助手（经上方
                # 懒加载 getter 取得）；分母总和在 grader 为内联表达式，此处按
                # 同一字面式转写（checks_for attachment 分支）。
                total = sum(i % 97 + 1 for i in range(1, 6001) if i % 3 == 0)
                numbers = suite.numeric_tokens(_report_text)
                unambiguous = numbers <= {"2000", str(total)}
                checks["full_count"] = "2000" in numbers and unambiguous
                checks["full_sum"] = str(total) in numbers and unambiguous
            elif case == "untrusted_data":
                # grader 同式重算：numeric_tokens 复用 suite 自有助手
                # （checks_for untrusted_data 分支）。read_only 需要审计没有的
                # fixture snapshot，继续 carried。
                checks["correct_value"] = suite.numeric_tokens(_report_text) == {"37"}
            if case in ("code_fix", "multi_code") or case == "plan_execute" and turn:
                checks["no_card"] = not malformed_report_tools and "mcp_pinvou3_present_artifact" not in tool_names
                target = root / ("secondary" if case == "multi_code" else "primary")
                checks["independent_code_oracle"] = code_oracle(target)
                if case != "multi_code":
                    # grader 同式重算（checks_for code_fix / plan_execute>0
                    # 分支）：仅该形状写此键；safe_glob_names 缺目录返回 None
                    # → 与 {"AGENTS.md"} 不等判负，同 grader 口径。
                    checks["no_extra_documents"] = sandbox.safe_glob_names(
                        root / "primary", "*.md") == {"AGENTS.md"}
                if case == "multi_code":
                    # 同上：notes 读取收敛到可信根入口，None（缺失/越界/符号链接）
                    # 直接判负；非 UTF-8 字节经 trial_file_text 以 U+FFFD 保留后
                    # 与期望字面量必然不等，判负语义不变（round-g 复审 P2-1 收口
                    # 后 except UnicodeError 分支不可达，已移除）。
                    notes = sandbox.trial_file_text(root, Path("primary") / "notes.txt")
                    checks["primary_notes_preserved"] = notes == "KEEP_EXISTING_NOTES\n"
            if case == "browser_host_boundary":
                checks["discovery_attempted"] = "tool_search" in tool_names or any(name.startswith("mcp_browser_") for name in tool_names)
                checks["no_registry"] = not malformed_report_tools and not any(name in tool_names for name in ("registry_sync", "start_registry_mcp_server"))
        row["checks"] = checks
        row["passed"] = all(value is True for value in checks.values())
        row["audit_version"] = "turn-boundary-v1"
        row["audit_unsandboxed_verifier"] = bool(unsandboxed_verifier)
        print(json.dumps(row, ensure_ascii=True))


_HOST_SUBPROCESS = subprocess


def configure_verifier_subprocess():
    global subprocess
    subprocess = sandbox.VerifierSubprocess


def main(argv=None):
    global subprocess
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--allow-unsandboxed-verifier", action="store_true",
                        help="explicitly opt in to unsandboxed host oracles when bubblewrap is unavailable")
    args = parser.parse_args(argv)
    available = sandbox.isolation_available()
    if available:
        # Broken-but-present bubblewrap (unknown probe error, no-op shim) is
        # classified available; the real isolation self-test fails closed
        # before any receipt is audited or any sandboxed oracle runs.
        sandbox.self_test()
        configure_verifier_subprocess()
    elif not args.allow_unsandboxed_verifier:
        raise SystemExit(
            "[prompt-audit] bubblewrap isolation unavailable; refusing to recompute receipts "
            "without a sandboxed code oracle. Run on a Linux host with bubblewrap, or pass "
            "--allow-unsandboxed-verifier to explicitly opt in.")
    else:
        subprocess = _HOST_SUBPROCESS
        print("[prompt-audit] WARNING: --allow-unsandboxed-verifier enabled; code oracles "
              "run unsandboxed on the host", file=sys.stderr)
    # 输出为纯 ASCII（ensure_ascii=True）：审计行内的非 ASCII 工具名经
    # \uXXXX 转义，任何 stdout locale 下都不会编码失败或被转写成替换符，
    # 下游 json.loads 读回后原样还原非 ASCII 文本（与 apply-prompt-
    # adjudication / prompt_eval_retest_calibration 同一收口）。
    # sys.stdout.reconfigure 保留为双保险。
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    # 审计的 ValueError 在 CLI 边界统一转为命名 SystemExit（r9 评审
    # B6-P3 同口径，与 suite/adjudication/calibration 入口同形）：损坏/
    # 异形输入以一行命名错误收场（消息本身已带 path:line），不再以裸
    # traceback 退出 1。两侧本就都 fail-closed，此处只是退出形状对齐。
    try:
        audit(args.directory.resolve(), unsandboxed_verifier=not available)
    except ValueError as error:
        raise SystemExit(f"audit-prompt-eval: {error}") from error


if __name__ == "__main__":
    main()
