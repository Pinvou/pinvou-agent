#!/usr/bin/env python3
"""Summarize safe results.jsonl receipts from eval-prompt-suite.py.

Token totals include failed tasks. Reasoning tokens are reported separately,
never added to completion tokens a second time. Missing usage stays visible.

Every output entry carries an explicit completeness verdict (round-16 review
P2, deepened by the round-17 and round-18 reviews): inputs with a sibling
manifest.json are reconciled against their own run plan (declared variant x
scenarios x models x repetitions, per-trial planned turns from case.json,
receipt/manifest run identity), checked per declared variant so receipts of
different variants cannot complete each other. Interrupted or foreign rows
make the verdict "incomplete" — a family truncated mid-plan still summarizes
in the default mode with that verdict plus a note on how the present data
enters the statistics — and receipts belonging to a different run than their
adjacent manifest make it "run_mismatch". When a per-trial planned turn count
is unavailable (missing case.json fixture, or a manifest without a declared
variant), a present family with fewer turns than the known plan floor for its
case type is still known-truncated and counts the same way. Verdicts are
attributed per group by the records the group actually includes: unplanned
rows and run mismatches mark the group they landed in, not whichever groups
their source input happens to declare. A group a manifest declares with no
rows of its own keeps that declared gap attributed to the declaring input:
another input supplying the group's records marks the merged group
"incomplete" instead of "complete" (round-19 review P2). --strict turns
any non-complete verdict other than legacy into a refusal. Receipt sets
without any manifest stay readable and are marked "legacy".
"""

import argparse
from collections import defaultdict
import json
import importlib.util
from pathlib import Path
import sys


_spec = importlib.util.spec_from_file_location(
    "prompt_family_stats", Path(__file__).with_name("summarize-prompt-community.py"))
family_stats = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(family_stats)


# 回执行里的 NaN/Infinity/-Infinity 与 1e400 形状的非有限数字词法按不可读
# 行拒绝（round-9/-10 评审）：实现折叠进 family_stats
# （summarize-prompt-community）单份维护，下方读取端经既有导入通道复用
# family_stats._reject_*。audit/adjudication/calibration 的各自副本属其他
# 文件，不在本折叠范围。

# 写端命名契约（round-9 评审）：trial 目录名由驱动端 trial_id() 定义，读端
# 反解调用同一函数而不是复写公式（漂移会静默错置完成度归账）。
_community_driver_spec = importlib.util.spec_from_file_location(
    "prompt_community_driver", Path(__file__).with_name("eval-prompt-community.py"))
community_driver = importlib.util.module_from_spec(_community_driver_spec)
_community_driver_spec.loader.exec_module(community_driver)


def percentile(values, fraction):
    # Folded delegate (round-10 review): the single percentile
    # implementation lives in family_stats (summarize-prompt-community.py)
    # with a digits parameter; this module keeps its historical 3-digit
    # rounding for external callers. Internal call sites go through
    # family_stats.percentile(..., digits=3) directly.
    return family_stats.percentile(values, fraction, digits=3)


def _observed_tokens_per_family(tokens, success):
    if not success:
        return None
    if "input_tokens" not in tokens or "output_tokens" not in tokens:
        return None
    total = family_stats.safe_sum([tokens["input_tokens"], tokens["output_tokens"]])
    if total is None:
        return None
    try:
        result = round(total / success, 1)
    except (OverflowError, ZeroDivisionError, ValueError):
        return None
    return result if family_stats.finite_number(result) else None


def summarize(rows, require_complete_families=True):
    # require_complete_families=False 供默认模式放行截断族出报告用：组级
    # completeness 已按逐份计划核对显式标记，统计只覆盖在场回执（说明见
    # completeness 的 note），--strict 在输出前拒绝（round-17 评审 P2）。
    families = family_stats.family_groups(rows, require_complete_families=require_complete_families)
    scenarios = defaultdict(list)
    for row in rows:
        scenarios[row["scenario"]].append(row)
    success = sum(all(row["passed"] for row in task) for task in families.values())
    usages = [row.get("observed_usage", row.get("usage")) for row in rows]
    usages = [usage for usage in usages if isinstance(usage, dict)]

    tokens = {}
    for field in ("input_tokens", "output_tokens", "cache_hit_tokens",
                  "cache_miss_tokens", "cache_write_tokens", "reasoning_tokens"):
        total = family_stats.safe_sum(usage.get(field) for usage in usages)
        if total is not None:
            tokens[field] = total
    requests = []
    for row in rows:
        raw_requests = row.get("model_requests")
        if isinstance(raw_requests, list):
            requests.extend(request for request in raw_requests if isinstance(request, dict))
    ttft = [request.get("ttft_ms") for request in requests
            if family_stats.finite_nonnegative(request.get("ttft_ms"))]
    # dependency_not_run rows never ran a model turn (elapsed_secs=0 by
    # writer contract): including them pulls turn_median_secs/elapsed_total
    # down and counts them as timing samples. Exclude them by the explicit
    # status, keep them visible in turns/passed and in the harness_failures
    # grouping below; the completeness verdict logic is unchanged.
    ran_rows = [row for row in rows if row.get("status") != "dependency_not_run"]
    elapsed_values = [row.get("elapsed_secs") for row in ran_rows
                      if family_stats.finite_nonnegative(row.get("elapsed_secs"))]
    elapsed_total = family_stats.safe_sum(row.get("elapsed_secs") for row in ran_rows)
    family_latencies = []
    for task in families.values():
        ran_task = [row for row in task if row.get("status") != "dependency_not_run"]
        elapsed = [row.get("elapsed_secs") for row in ran_task]
        if elapsed and all(family_stats.finite_nonnegative(value) for value in elapsed):
            total = family_stats.safe_sum(elapsed)
            if total is not None:
                family_latencies.append(total)
    return {
        "turns": len(rows), "passed_turns": sum(row["passed"] for row in rows),
        "families": len(families), "passed_families": success,
        "elapsed_total_secs": round(elapsed_total, 3) if elapsed_total is not None else None,
        "turn_median_secs": family_stats.safe_median(elapsed_values, 3),
        "turn_p90_secs": family_stats.percentile(elapsed_values, 0.9, digits=3),
        "family_median_secs": family_stats.safe_median(family_latencies, 3),
        "request_count": len(requests), "ttft_samples": len(ttft),
        "request_ttft_median_ms": family_stats.percentile(ttft, 0.5, digits=3),
        "request_ttft_p90_ms": family_stats.percentile(ttft, 0.9, digits=3),
        "tool_calls": sum(family_stats._safe_count(row.get("tool_calls")) for row in rows),
        "failed_tools": sum(family_stats._safe_count(row.get("failed_tools")) for row in rows),
        "unsettled_tools": sum(family_stats._safe_count(row.get("unsettled_tools", 0)) for row in rows),
        "tool_accounting_corrections": sum(row.get("tool_accounting_changed") is True for row in rows),
        "partial_usage_turns": sum(row.get("usage_partial", row.get("usage") is None) is True for row in rows),
        "turns_missing_usage": len(rows) - len(usages), "usage": tokens,
        "observed_tokens_per_successful_family": _observed_tokens_per_family(tokens, success),
        "scenarios": {name: {
            "passed_turns": sum(row["passed"] for row in task), "turns": len(task),
            "median_secs": family_stats.safe_median(
                [row.get("elapsed_secs") for row in task
                 if row.get("status") != "dependency_not_run"
                 and family_stats.finite_nonnegative(row.get("elapsed_secs"))], 3),
            # dependency_session_available is a harness-side fact, not a
            # model-check failure: list it separately so skipped-turn rows
            # cannot read as model failures in the failed_checks section.
            "failed_checks": [key for row in task for key, passed in row["checks"].items()
                              if not passed and key != "dependency_session_available"],
            "harness_failures": [key for row in task for key, passed in row["checks"].items()
                                 if not passed and key == "dependency_session_available"],
        } for name, task in sorted(scenarios.items())},
    }


def planned_turn_counts(directory, manifest, manifest_path=None):
    """suite 布局的计划轮数：output/m{model_index}-r{repetition}-{case}/case.json
    的 prompts 长度即该 trial 的计划轮数（运行器在逐 turn 回执之前落盘该
    文件）。键带清单声明的变体（round-17 评审 P2）：计划核对按变体分别
    进行，turn_counts 必须与 (variant, model, repetition, scenario) 对账
    键同形。未启动的 trial 无此文件，不计入——其对账项由 gaps 的 missing
    覆盖。清单未声明 variant（community 驱动的 trials/ 布局）交给
    community_trial_counts：trial 目录名是内容哈希，按声明计划反解归账键，
    损坏夹具同入 degraded，而不是空表弱口径（round-8 评审 M-2）。

    返回 (counts, degraded)（r2 评审 M2）：在场而不可核对的 trial——
    case.json 损坏（JSON/OSError）或 prompts 缺失/为空——计入 degraded，
    其计划轮数不可判定；调用方必须把对账标为不可判定而不是让它跌进
    「从 0 连续」弱口径冒充 complete。"""
    variant = manifest.get("variant")
    if not variant:
        return community_trial_counts(directory, manifest, manifest_path)
    counts = {}
    degraded = []
    shown = str(manifest_path) if manifest_path is not None else "run manifest"
    repetitions = family_stats.manifest_repetitions(manifest, shown_as=shown)
    models = manifest.get("model_ids") or []
    scenarios = manifest.get("scenarios") or []
    # 交叉积上限（round-r3 评审 P2-4）：repetitions 上限只钉住单一维度，
    # model_ids/scenarios 无长度上限——cap 合法的 1e6 × 10 × 10 形状会在
    # 下面的逐格 stat 循环里走 ~1e8 格（实测 ~10 分钟/份）。按各维长度
    # 计积（不构建列表），超 MAX_EXPECTED_CELLS 指名拒绝后再进入循环。
    family_stats.checked_plan_cells(shown, [variant], models, repetitions, scenarios)
    for index, model in enumerate(models):
        for repetition in range(repetitions):
            for case in scenarios:
                key = (variant, model, repetition, case)
                trial_dir = directory / f"m{index}-r{repetition}-{case}"
                fixture = trial_dir / "case.json"
                if not trial_dir.is_dir():
                    # 声明过的 trial 目录被换成普通文件时 fixture.exists()
                    # 为假，原先按「未启动 trial」静默跳过（community 布局
                    # 对同一形状 round-9 已入 degraded，suite 布局漏了这一
                    # 半——round-10 评审）：目录在但不是目录 → 同入
                    # degraded；真缺失 → 未启动，维持跳过。
                    if trial_dir.exists():
                        degraded.append(key)
                    continue
                if not fixture.exists():
                    continue
                if not fixture.is_file():
                    # 在场但不是普通文件（如被换成目录）：计划轮数同样不可
                    # 判定，与损坏 case.json 同入 degraded，而不是按未启动
                    # trial 跌进 missing 弱口径冒充 complete（round-7 评审
                    # m-2；community 侧 manifest_of 对同形输入直接拒绝）。
                    degraded.append(key)
                    continue
                try:
                    data = json.loads(fixture.read_text(encoding="utf-8"))
                except (ValueError, OSError, RecursionError):
                    degraded.append(key)
                    continue
                # JSON 合法但顶层不是对象（null/[]/42）：.get 会以裸
                # AttributeError 出局且不带路径（round-10 评审）——与解析
                # 失败同入 degraded，而不是崩溃。
                prompts = data.get("prompts") if isinstance(data, dict) else None
                if isinstance(prompts, list) and prompts:
                    counts[key] = len(prompts)
                else:
                    # 在场但结构损坏（无 prompts / 空列表 / 非对象顶层）：
                    # 计划轮数同样不可核对，与解析失败同入 degraded。
                    degraded.append(key)
    return counts, degraded


def community_trial_counts(directory, manifest, manifest_path=None):
    """community 布局（清单未声明 variant）的 trial 计划轮数对账（round-8
    评审 M-2）：eval-prompt-community 驱动的 trial 目录是
    trials/trial-<sha256("{variant}:{repetition}:{case}")[:16]>/case.json
    （eval-prompt-community 的 trial_id 公式；目录名不含模型——社区协议单
    模型单输出目录）。哈希不可逆：按清单声明的 scenarios × repetitions ×
    配对变体（community 协议恒为 baseline/candidate，PAIRED_VARIANTS）重算
    trial 名反解归账键；对不上声明计划的目录不归属（外来 trial 由回执侧
    unplanned/run_mismatch 通道负责）。在场 case.json 可核对时计入 counts，
    损坏/非常规文件/结构损坏与 suite 布局同入 degraded——否则完整连续的
    回执在「从 0 连续」弱口径下冒充 complete，--strict 也放行。

    返回与 planned_turn_counts 同形的 (counts, degraded)，degraded 项为
    (variant, model, repetition, scenario) 四元组，下游 JSON 渲染同构。"""
    scenarios = manifest.get("scenarios") or []
    models = (manifest.get("model_ids")
              or ([manifest["model_id"]] if manifest.get("model_id") else []))
    if not scenarios:
        # 未声明场景：没有任何可对账的 trial，回执侧对账本就以
        # unstructured/legacy 处理（input_plan_gaps 返回 None）。
        return {}, []
    if len(models) != 1:
        # 声明了 model_ids 却非单模型（round-10 评审）：归账键不可构造，
        # 而回执侧 input_plan_gaps 只在缺 scenarios/model_ids 时才按无
        # 清单处理——静默返回空表会让损坏 trial case.json 对 --strict
        # 隐身。仓内没有写入方产出该形状（community driver 声明单
        # model_id）；命名拒绝优于静默跳过。
        shown = str(manifest_path) if manifest_path is not None else "community manifest"
        raise ValueError(
            f"{shown}: community layout reconciles exactly one model_id, "
            f"manifest declares {len(models)}")
    trials = directory / "trials"
    if not trials.is_dir():
        return {}, []
    keys_by_trial = {}
    shown = str(manifest_path) if manifest_path is not None else "community manifest"
    repetitions = family_stats.manifest_repetitions(manifest, shown_as=shown)
    # 交叉积上限（round-r3 评审 P2-4）：keys_by_trial 反解表按
    # PAIRED_VARIANTS × repetitions × scenarios 物化，model_ids/scenarios
    # 无长度上限时 cap 合法的声明会物化 1e8+ 哈希键。按各维长度计积，
    # 超 MAX_EXPECTED_CELLS 指名拒绝后再进入反解循环。
    family_stats.checked_plan_cells(shown, family_stats.PAIRED_VARIANTS, models,
                                    repetitions, scenarios)
    for variant in family_stats.PAIRED_VARIANTS:
        for repetition in range(repetitions):
            for case in scenarios:
                keys_by_trial[f"trial-{community_driver.trial_id(variant, repetition, case)}"] = (
                    variant, models[0], repetition, case)
    counts = {}
    degraded = []
    for entry in sorted(trials.iterdir()):
        if not entry.is_dir():
            # 与 suite 布局同口径（round-9 评审）：声明过的 trial 名被换成
            # 普通文件时计划轮数不可判定——同入 degraded，而不是静默跳过
            # 让该 trial 冒充 complete（--strict 放行）。
            declared = keys_by_trial.get(entry.name)
            if declared is not None:
                degraded.append(declared)
            continue
        key = keys_by_trial.get(entry.name)
        if key is None:
            continue
        fixture = entry / "case.json"
        if not fixture.exists():
            continue
        if not fixture.is_file():
            # 与 suite 布局同口径：在场但不是普通文件（被换成目录等），
            # 计划轮数不可判定，计入 degraded。
            degraded.append(key)
            continue
        try:
            data = json.loads(fixture.read_text(encoding="utf-8"))
        except (ValueError, OSError, RecursionError):
            degraded.append(key)
            continue
        # JSON 合法但顶层不是对象（null/[]/42）：与 suite 布局同口径，
        # .get 会以裸 AttributeError 出局且不带路径——同入 degraded。
        prompts = data.get("prompts") if isinstance(data, dict) else None
        if isinstance(prompts, list) and prompts:
            counts[key] = len(prompts)
        else:
            degraded.append(key)
    return counts, degraded


def group_completeness(variant, model, plans, unstructured=()):
    """单组的完成度标记（round-16 评审 P2，round-17/18 评审深化）。组的
    状态对应它实际纳入统计的记录（round-18 评审 P2）：
    - legacy：输入都没有运行清单——历史档案保持现读法，完成度不可核对；
    - unplanned：有清单输入，但没有任何清单声明该 variant/model；
    - complete / incomplete：missing/partial 只来自声明该组的清单（计划
      核对本身按每份输入声明的变体分别进行，round-17 评审 P2）；清单
      声明了该组而那份输入整组无行时，声明缺项同样保留在那份输入的分
      组事实里（round-19 评审 P2）——另一份输入补齐了该组记录不得把
      组冒充成 complete，明细保留缺项来源输入；
      unplanned/已知截断（truncated_families，round-18 评审 P2）按记录
      实际落入的组归账——合并多份报表时，计划外记录可能来自一份不声明
      该组的输入，声明筛选不得把它丢掉；
    - run_mismatch：按组内实际回执的运行身份与身旁清单比对（round-18
      评审 P2）——同一份报表里其他组的身份差异不得扩散到回执身份正常
      的组；与覆盖缺口并存时优先标记身份问题，缺口明细仍并列输出。
      计划轮数不可核对（degraded_plan_counts，r2 评审 M2）与缺口同类：
      在场而 case.json 损坏的试次关掉弱口径假绿，组按 incomplete 标注。
    非 complete/legacy 的组在 --strict 下一律拒绝。"""
    if not plans:
        # r2 评审 minor：区分「旁无清单」与「清单在而缺计划结构」——后者
        # 的注必须如实说明缺的是结构，不是清单文件。
        if unstructured:
            return {"status": "legacy",
                    "note": ("manifest%s beside the receipts lack plan structure "
                             "(scenarios/model_ids); completeness not verifiable"
                             % ("s" if len(unstructured) > 1 else ""))}
        return {"status": "legacy",
                "note": "no manifest beside any receipt; completeness not verifiable"}
    details = []
    mismatches = []
    declares_group = False
    for path, _, _, per_group in plans:
        facts = per_group.get((variant, model))
        if facts is None:
            continue
        declares_group = declares_group or facts["declares"]
        if facts["run_mismatch"]:
            mismatches.append({"receipts_file": str(path), **facts["run_mismatch"]})
        if (facts["missing"] or facts["partial"] or facts["unplanned"]
                or facts["truncated"] or facts.get("degraded")):
            details.append({"receipts": str(path),
                            "missing": [list(entry) for entry in facts["missing"]],
                            "partial_turns": [list(entry) for entry in facts["partial"]],
                            "unplanned": [list(entry) for entry in facts["unplanned"]],
                            "truncated_families": [list(entry) for entry in facts["truncated"]],
                            "degraded_plan_counts": [list(entry) for entry in facts.get("degraded", [])]})
    completeness = {}
    if mismatches:
        completeness["status"] = "run_mismatch"
        completeness["run_mismatches"] = mismatches
        completeness["note"] = ("receipts belong to a different run than their adjacent "
                                "manifest declares; the group summarizes those receipts "
                                "as-is, so the manifest's plan scope is not established "
                                "for them")
    elif not declares_group:
        completeness["status"] = "unplanned"
        completeness["note"] = "no run manifest among the inputs declares this variant/model"
    else:
        completeness["status"] = "incomplete" if details else "complete"
    if details:
        completeness["inputs"] = details
        if completeness["status"] == "incomplete":
            # 默认模式放行截断族/缺试次的组出报告（round-17 评审 P2），
            # 必须说明这组数据如何计入统计。
            completeness["note"] = ("statistics cover the receipts present: turns and pass "
                                    "counts include every receipt present, a truncated family "
                                    "still counts as one family over its present turns, and "
                                    "missing trials shrink family counts, so family-level pass "
                                    "rates describe the observed subset rather than the "
                                    "declared plan")
    return completeness


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path, nargs="+")
    parser.add_argument("--strict", action="store_true",
                        help="拒绝不满足自身运行计划的报告，而不是标记 completeness")
    args = parser.parse_args()
    # stderr 与 stdout 同钉（round-f/N6 复审）：gaps 明细按
    # ensure_ascii=False 输出，收据字符串可能携带孤立代理字符
    # （合法 JSON 转义 \ud800 还原即成），stderr 编码跟随 locale 时会在
    # 报告输出中途 UnicodeEncodeError；backslashreplace 使其可见且不致命。
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8", errors="backslashreplace")
    groups = defaultdict(list)
    keys = set()
    plans = []
    # 旁有 manifest.json 但缺计划结构（无 scenarios/model_ids，r2 评审
    # minor）：完成度同样不可核对，但 legacy 的「旁无清单」注不该冤枉它。
    unstructured = []
    for path in args.receipts:
        part = []
        # 回执读取端钉 UTF-8：回执含中文 model/note，裸 read_text 在 C locale
        # 下对合法内容即 UnicodeDecodeError（round-h 评审 P3，与 round-f/-g
        # 读取端钉族同口径）。解码失败点名文件与行号（round-6 评审 m-4 族，
        # 与 suite 装载器的 results.jsonl 行解码同口径）。
        try:
            lines = path.read_text(encoding="utf-8").splitlines()
        except OSError as error:
            raise ValueError(f"{path}: unreadable receipts ({error})") from error
        except UnicodeDecodeError as error:
            # read_text 解码整份文件：坏字节在逐行 json.loads 之前就抛出，
            # 不带路径（round-7 评审 M-2）。与 OSError 同层点名文件。
            raise ValueError(f"{path}: undecodable receipts ({error})") from error
        for number, line in enumerate(lines, 1):
            try:
                row = json.loads(line, parse_constant=family_stats._reject_json_constant,
                            parse_float=family_stats._reject_nonfinite_float)
            except (ValueError, RecursionError) as error:
                raise ValueError(f"{path}:{number}: unreadable receipt line ({error})") from error
            if not isinstance(row, dict):
                raise ValueError(f"{path}:{number}: receipt row is not an object")
            # 去重/分组键用稳定 id（model_id，缺失时回退 model 兼容旧回执）；
            # model 显示名不参与聚合（round-i 评审，与 community 汇总同口径）。
            # 缺字段点名文件与行号（round-7 评审 m-4）：JSON 合法但 schema
            # 缺键时裸 KeyError 无从定位是哪份回执的哪一行。
            try:
                variant = row["variant"]
                model = family_stats.model_key(row)
                repetition = row["repetition"]
                scenario = row["scenario"]
                turn = row["turn"]
                # summarize() 的通过统计直接索引 passed（round-8 评审 minor）：
                # 缺键同样在读取端点名文件与行号，而不是在聚合深处抛无路径
                # 的 KeyError。
                row["passed"]
                # failed_checks iterates row["checks"] for every scenario
                # block (round-2 review P3): a missing checks object must
                # name this file and line here, not crash the aggregation.
                row["checks"]
            except KeyError as error:
                raise ValueError(
                    f"{path}:{number}: receipt row missing field {error}") from error
            run_id = row.get("run_id")
            if run_id is not None and not isinstance(run_id, str):
                raise ValueError(f"{path}:{number}: receipt row run_id must be a string or null")
            # Identity typing mirrors validate_row_identity and the community
            # reader: a wrong-typed identity field (scenario 5 vs "consult")
            # would otherwise crash family_groups/input_plan_gaps with a bare
            # pathless TypeError (sorted(set(...)) mixing int/str keys).
            # Explicit nulls are rejected too (round-r2 P3): the 17a041a5f
            # typing mirror copied validate_row_identity's run_id None
            # exemption, so a hand-edited row with scenario=null still
            # crashed aggregation with a bare pathless TypeError
            # (sorted(groups.items()) at the group loop). Only run_id keeps
            # the null legacy allowance; writers never emit null identity
            # fields.
            for field in ("variant", "model_id", "model", "scenario"):
                if field in row and not isinstance(row[field], str):
                    raise ValueError(f"{path}:{number}: receipt row {field} must be a string")
            for field in ("repetition", "turn"):
                value = row[field]
                if isinstance(value, bool) or not isinstance(value, int):
                    raise ValueError(f"{path}:{number}: receipt row {field} must be an integer")
                # 负 repetition 通过上面的 plain-int 检查，但会在
                # family_groups 里以裸无路径 ValueError（"incomplete task
                # family"）出局（round-r9 评审 B7 探针：repetition -1）：
                # 与 manifest_repetitions 同一条命名口径，在读取端点名文件
                # 与行号。负 turn 此前被读取端放行、与 repetition 不对称
                # （round-r12 评审 P3）：合法写端从不产出负 turn，放行只会
                # 在计划对账/聚合深处以路径不清的形状出局——同一条命名口径
                # 覆盖两个计数字段。
                if value < 0:
                    raise ValueError(f"{path}:{number}: receipt row {field} must be a "
                                     f"non-negative integer (got {value!r})")
            # Absurd repetition values are rejected at the same named
            # convention (round-r14 F2, mirroring the community reader's
            # repetition cap): a huge repetition passes the plain-int and
            # non-negative checks above, then either dies in the family
            # aggregation with a bare pathless ValueError or is silently
            # aggregated when no declared count is available — same sanity
            # cap as the turn field below.
            if row["repetition"] > family_stats.MAX_RECEIPT_REPETITION:
                raise ValueError(f"{path}:{number}: receipt row repetition {row['repetition']} "
                                 f"exceeds the sanity cap of {family_stats.MAX_RECEIPT_REPETITION} "
                                 f"(corrupt or hand-edited receipt)")
            # Absurd turn values are rejected instead of flowing into the
            # gap classification (round-r2 P3 cardinality caps; same named
            # convention as the community reader and manifest_repetitions).
            if row["turn"] > family_stats.MAX_RECEIPT_TURN:
                raise ValueError(f"{path}:{number}: receipt row turn {row['turn']} "
                                 f"exceeds the sanity cap of {family_stats.MAX_RECEIPT_TURN} "
                                 f"(corrupt or hand-edited receipt)")
            key = (variant, model, repetition, scenario, turn)
            try:
                hash(key)
                hash(run_id)
            except TypeError as error:
                raise ValueError(
                    f"{path}:{number}: receipt row has unhashable key/run_id field") from error
            if type(row["passed"]) is not bool:
                raise ValueError(f"{path}:{number}: receipt row passed must be a boolean")
            checks = row["checks"]
            # 空 checks 对象此前随 all() 的空值真值空过、按通过轮计账：
            # 聚合用 checks 的 completed 键喂维度分母，空对象属损坏输出
            # 而非干净通过。community 读取端对同一形状已要求非空且含
            # completed；此处补齐非空拒绝（round-r12 评审 P3），错误信息
            # 保持同一信息族（原有断言按子串匹配继续命中）。
            if not isinstance(checks, dict) or not checks or not all(type(value) is bool for value in checks.values()):
                raise ValueError(f"{path}:{number}: receipt row checks must be an "
                                 "object of booleans and non-empty")
            if key in keys:
                raise ValueError(f"duplicate receipt: {key}")
            keys.add(key)
            part.append(row)
            groups[(variant, model)].append(row)
        manifest = family_stats.manifest_of(path)
        if manifest is not None:
            # 逐份输入按其自身运行计划核对完成度（round-16 评审 P2）：中断
            # 后留下的一组完整记录不再冒充完整报告——默认显式标记（输出行
            # completeness 字段 + stderr 警告），--strict 改为拒绝。声明了
            # 计划而回执为空时没有可标记的输出行，一律拒绝。manifest 缺
            # scenarios/model_ids 时 gaps 为 None：按无清单输入处理。
            try:
                turn_counts, degraded_plans = planned_turn_counts(
                    path.parent, manifest, manifest_path=path)
            except ValueError as error:
                # 布局拒绝（如声明多模型的 community 清单，round-10 评审）
                # 走 CLI 的命名退出约定，而不是裸 traceback。
                raise SystemExit(str(error)) from error
            gaps = family_stats.input_plan_gaps(
                path, part, turn_counts=turn_counts)
            if gaps is None:
                unstructured.append(path)
                continue
            if degraded_plans:
                # r2 评审 M2：在场而不可核对的计划轮数（case.json 损坏）关闭
                # 弱口径假绿——对账不可判定即不完整：默认标注明细（输出行
                # completeness + stderr 警告携带 degraded_plan_counts），
                # --strict 拒绝。
                gaps["degraded_plan_counts"] = [list(entry) for entry in degraded_plans]
                gaps["complete"] = False
            if not part:
                raise SystemExit(f"{path}: the run manifest declares a plan but the "
                                 "receipt set is empty; refusing to emit an empty report")
            # 已知截断（round-18 评审 P2）：逐 trial 计划轮数缺失时（夹具
            # 未落盘/损坏，或清单未声明 variant 的社区布局），对账退化为
            # 「从 0 连续」弱口径，尾部截断检不出。已知 case 类型的计划轮
            # 数下限（family_groups 同源口径）是可靠判据：在场轮数低于下
            # 限的族必然未收齐——计入对账结果，默认模式标注统计口径，
            # --strict 拒绝；在场轮数不低于下限时保持既有判断。
            family_turns = defaultdict(set)
            for row in part:
                family_turns[(row["variant"], family_stats.model_key(row),
                              row["repetition"], row["scenario"])].add(row["turn"])
            truncated = sorted(key for key, turns in family_turns.items()
                               if len(turns) < family_stats.planned_family_turns(key[3]))
            if truncated:
                gaps["truncated_families"] = [list(entry) for entry in truncated]
                gaps["complete"] = False
            # 按组归账完成度事实（round-18 评审 P2）：missing/partial 只归
            # 入声明该组的清单；unplanned/已知截断/身份不符按记录实际落入
            # 的组归账——组的状态对应它实际纳入统计的记录，其他组的身份
            # 差异不得扩散到回执身份正常的组。
            declared_run = manifest.get("run_id")
            declared_models = (manifest.get("model_ids")
                               or ([manifest["model_id"]] if manifest.get("model_id") else []))
            group_part = defaultdict(list)
            for row in part:
                group_part[(row["variant"], family_stats.model_key(row))].append(row)
            per_group = {}
            for group, rows_of_group in group_part.items():
                runs_of_group = {row.get("run_id") for row in rows_of_group}
                declares = (manifest.get("variant") in (None, group[0])
                            and group[1] in declared_models)
                per_group[group] = {
                    "declares": declares,
                    "missing": sorted(entry for entry in gaps["missing"]
                                      if (entry[0], entry[1]) == group) if declares else [],
                    "partial": sorted(entry for entry in gaps["partial"]
                                      if (entry[0], entry[1]) == group) if declares else [],
                    "unplanned": sorted(entry for entry in gaps["unplanned"]
                                        if (entry[0], entry[1]) == group),
                    "truncated": sorted(entry for entry in truncated
                                        if (entry[0], entry[1]) == group),
                    "degraded": sorted(entry for entry in degraded_plans
                                       if (entry[0], entry[1]) == group) if declares else [],
                    # 空 run_id 在裁决绑定端已拒绝（round-5 评审）：仍以空串
                    # 抵达汇总的清单必然来自外部/损坏输入，按显式 run_mismatch
                    # 归账，而不是落入 None 分支伪装成 complete（round-6 评审
                    # m-4：`if declared_run` 的真值短路让空串清单保持组级
                    # verdict "complete"，与「显式 run 不符」的承诺不一致）。
                    "run_mismatch": ({"manifest": declared_run,
                                      "receipts": sorted(str(value) for value in runs_of_group)}
                                     if declared_run is not None
                                     and (declared_run == "" or runs_of_group != {declared_run})
                                     else None),
                }
            # 清单声明而本输入整组无行的组（round-19 评审 P2）：声明缺项
            # 保留在该输入的分组事实里——合并多份报表时另一份输入提供了该
            # 组记录，组不得因此冒充 complete，声明输入的缺项也不得从默认
            # JSON 消失（stderr 警告与 --strict 拒绝之外的第二道保留）。
            # missing 项必属本输入声明的计划（variants × model_ids），组键
            # 与上方 declares 判定一致，declares 恒为 True；这些组没有本
            # 输入的回执，行级归账（unplanned/truncated/run_mismatch）无
            # 从谈起，一律留空。
            for group in sorted({(entry[0], entry[1]) for entry in gaps["missing"]}
                                - set(group_part)):
                per_group[group] = {
                    "declares": True,
                    "missing": sorted(entry for entry in gaps["missing"]
                                      if (entry[0], entry[1]) == group),
                    "partial": [],
                    "unplanned": [],
                    "truncated": [],
                    "degraded": sorted(entry for entry in degraded_plans
                                       if (entry[0], entry[1]) == group),
                    "run_mismatch": None,
                }
            plans.append((path, manifest, gaps, per_group))
    for path, _, gaps, _ in plans:
        if not gaps["complete"]:
            print(f"[summarize-prompt-eval] {path}: receipts do not satisfy their own run "
                  f"manifest: {json.dumps(gaps, ensure_ascii=False)}", file=sys.stderr)
    family_stats.provenance.validate_revisions(
        [row for rows in groups.values() for row in rows])
    summarized = []
    for (variant, model), rows in sorted(groups.items()):
        runs = {row.get("run_id") for row in rows}
        if len(runs) != 1:
            raise ValueError("mixed or missing run_id receipts; summarization binds to exactly one run")
        display = next((row.get("model") for row in rows if row.get("model")), None) or model
        summarized.append(dict(variant=variant, model_id=model, model=display,
                               run_id=next(iter(runs)),
                               completeness=group_completeness(variant, model, plans, unstructured),
                               # 默认模式放行多轮试次中途截断的组：不再让整族断言
                               # 抛掉整份报告（round-17 评审 P2），截断由
                               # completeness 标记 incomplete 并说明统计口径；
                               # --strict 在下方输出前拒绝。
                               **summarize(rows, require_complete_families=False)))
    if args.strict and any(entry["completeness"]["status"] != "complete"
                           and entry["completeness"]["status"] != "legacy"
                           for entry in summarized):
        raise SystemExit("--strict: receipts do not satisfy their run manifests; "
                         "refusing to summarize an incomplete report")
    if args.strict and any(not gaps["complete"] for _, _, gaps, _ in plans):
        raise SystemExit("--strict: some input carries plan gaps for models with no "
                         "receipt rows at all; refusing to summarize an incomplete report")
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    print(json.dumps(summarized, ensure_ascii=False, indent=2, allow_nan=False))


if __name__ == "__main__":
    main()
