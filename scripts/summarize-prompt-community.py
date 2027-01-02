#!/usr/bin/env python3
"""Summarize complete paired trials; keep outcome, workflow and safety distinct."""

import argparse
from collections import Counter, defaultdict
import json
import math
from pathlib import Path
import random
import statistics
import sys
import importlib.util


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



_spec = importlib.util.spec_from_file_location(
    "stats_provenance", Path(__file__).with_name("prompt_eval_provenance.py"))
provenance = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(provenance)


# 社区协议的配对变体（eval-prompt-community 驱动恒以这两个变体把
# baseline/candidate 写进同一份回执；配对聚合只接受这两侧）。
PAIRED_VARIANTS = ("baseline", "candidate")


MAX_SAFE_METRIC_INT = 2 ** 53

# Persisted cardinality caps (round-r2 P3): a hand-edited manifest or receipt
# with an absurd repetition/turn count previously materialized range()/list()
# of that size (probed: repetitions=1e9 hangs/OOMs; turn=5e6 with an absent
# case.json pulled +221 MiB into the weak-phrase partial check). Honest
# corpora run a handful of repetitions and at most a few turns per trial.
MAX_DECLARED_REPETITIONS = 1_000_000
MAX_RECEIPT_TURN = 1_000_000
# Per-row repetition cap (round-r14 F2): mirrors MAX_RECEIPT_TURN for the
# other counting field. A hand-edited manifest-less row with a huge
# repetition (probed: 10**400) passed this reader and died inside
# family_groups with the bare pathless "incomplete task family" ValueError
# once --repetitions (or a manifest) supplied the declared count; without a
# declared count the legacy path silently aggregated it. Honest corpora run
# a handful of repetitions, far below the cap.
MAX_RECEIPT_REPETITION = 1_000_000
# 计划交叉积本身的上限（round-r3 评审 P2）：上面的上限只钉住单一维度，
# model_ids/scenarios 是清单可控且无长度上限的数组——cap 合法的
# repetitions=1e6 × 10 models × 10 scenarios 仍会物化 2e8 个期望格
# （实测 ~41 GiB，suite 逐格 stat 循环 ~10 分钟/份）。诚实语料的各维
# 乘积离这个上限差几个数量级。
MAX_EXPECTED_CELLS = 1_000_000


def finite_number(value):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    if isinstance(value, int) and abs(value) > MAX_SAFE_METRIC_INT:
        return False
    try:
        return math.isfinite(float(value))
    except (OverflowError, ValueError):
        return False


def finite_nonnegative(value):
    return finite_number(value) and value >= 0


def safe_sum(values, nonnegative=True):
    """Sum finite numbers, returning None if the sum leaves float range.

    Per-value ints above MAX_SAFE_METRIC_INT (2**53) are already rejected
    upstream by finite_number, so the running total cannot silently
    overflow through the int path; the live overflow path is the float sum
    (two ~1e308 samples), which is why the total is converted/checked after
    every addition and the field is omitted on overflow. A field whose
    every supplied value was invalid (no valid samples) is also omitted
    rather than reported as a misleading zero; genuinely missing fields
    (None) still sum to zero to preserve the existing schema.
    """
    total = 0
    seen = False
    invalid = False
    for value in values:
        if value is None:
            continue
        valid = finite_nonnegative(value) if nonnegative else finite_number(value)
        if not valid:
            invalid = True
            continue
        seen = True
        try:
            total += value
            if not math.isfinite(float(total)):
                return None
        except (OverflowError, ValueError):
            return None
    if invalid and not seen:
        return None
    return total


def safe_median(values, digits=3):
    numbers = sorted(value for value in values if finite_number(value))
    if not numbers:
        return None
    middle = len(numbers) // 2
    try:
        if len(numbers) % 2:
            result = numbers[middle]
        else:
            # Divide before adding so two 1e308 values do not overflow to inf.
            result = float(numbers[middle - 1]) / 2 + float(numbers[middle]) / 2
        if not math.isfinite(float(result)):
            return None
        return round(result, digits)
    except (OverflowError, ValueError):
        return None


def percentile(values, q, digits=4):
    """Single percentile implementation for both summarizers (round-10
    review fold): the eval summarizer passes digits=3 at its call sites,
    the community default stays 4 digits."""
    values = sorted(value for value in values if finite_number(value))
    if not values:
        return None
    index = (len(values) - 1) * q
    low = int(index)
    high = min(low + 1, len(values) - 1)
    try:
        result = values[low] + (values[high] - values[low]) * (index - low)
        if not math.isfinite(float(result)):
            return None
        return round(result, digits)
    except (OverflowError, ValueError):
        return None


def pass_power(successes, attempts, k):
    return math.comb(successes, k) / math.comb(attempts, k) if successes >= k else 0.0


def model_key(row):
    """稳定聚合键：优先 model_id（运行 profile 的稳定 id），旧回执缺失时
    回退显示名 model（向后兼容）。别名/显示名只作展示，不得参与去重、
    分组与配对——别名改写会把同一运行拆成多组或把不同运行并成一组
    （round-i 评审）。"""
    return row.get("model_id") or row["model"]


def planned_family_turns(scenario):
    """已知 case 类型的单 trial 计划轮数下限（与 family_groups 的完成判
    定同源，round-18 评审 P2）：多轮 case 类型计划 2 轮，其余 1 轮。逐
    trial 计划轮数（case.json）缺失时，这是唯一可靠的截断判据——在场
    轮数低于下限的族必然未收齐，不能因「从 0 连续」弱口径而冒充完整。"""
    return 2 if scenario in ["artifact", "unbound_artifact", "plan_execute", "skill"] else 1


def family_turn_floors(rows):
    """逐份输入的计划轮数下限表（round-3 复审 minor）：按
    planned_family_turns 为每个在场计划项注入下限口径，让尾截断的多轮族
    （只有 turn0）在 input_plan_gaps 阶段就被结构化拒绝，而不是到
    family_groups 才以裸 ValueError traceback 出局。口径与 family_groups
    的相等判定同源，不引入新的拒绝面。（round-10 评审措辞修正：community
    driver 实际逐 trial 写 case.json——本入口只按下限对账，逐 trial 的
    完整损坏降级契约由 summarize-prompt-eval 的 --strict 入口持有。）"""
    floors = {}
    for row in rows:
        key = (row["variant"], model_key(row), row["repetition"], row["scenario"])
        floors[key] = planned_family_turns(row["scenario"])
    return floors


def validate_row_identity(row):
    """Reject row identity fields that would make grouping/run binding raise
    a bare TypeError (unhashable values, non-string run IDs). Legacy rows may
    omit run_id (null)."""
    run_id = row.get("run_id")
    if run_id is not None and not isinstance(run_id, str):
        raise ValueError("receipt row run_id must be a string or null")
    for field in ("variant", "model_id", "model", "scenario"):
        if field in row and row[field] is not None:
            if not isinstance(row[field], str):
                raise ValueError(f"receipt row {field} must be a string")
    for field in ("repetition", "turn"):
        if field in row:
            value = row[field]
            if isinstance(value, bool) or not isinstance(value, int):
                raise ValueError(f"receipt row {field} must be an integer")


def family_groups(rows, repetitions=None, require_complete_families=True):
    provenance.validate_revisions(rows)
    groups = defaultdict(list)
    keys = set()
    for row in rows:
        validate_row_identity(row)
        key = (row["variant"], model_key(row), row["repetition"], row["scenario"], row["turn"])
        if key in keys:
            raise ValueError("duplicate user-turn receipt")
        keys.add(key)
        groups[(model_key(row), row["variant"], row["scenario"], row["repetition"])].append(row)
    for (_, _, case, repetition), turns in groups.items():
        expected = planned_family_turns(case)
        if repetition < 0 or repetitions is not None and repetition >= repetitions:
            raise ValueError("incomplete task family")
        # 轮次不齐默认仍是硬错误；通用汇总默认模式改为放行截断族出报告、
        # 由 completeness 显式标记并说明统计口径，--strict 在入口拒绝
        # （round-17 评审 P2）。负/越界 repetition 属数据损坏，不受此开关
        # 影响。
        if require_complete_families and sorted(row["turn"] for row in turns) != list(range(expected)):
            raise ValueError("incomplete task family")
    return groups


def manifest_repetitions(manifest, shown_as="run manifest"):
    """Declared repetitions as a plain non-negative int within the sane
    cardinality cap, named on misshape.

    A string "3" reaches range() and dies with a bare pathless TypeError
    (same named-error convention as the other persisted-shape guards). An
    absurd count (1e9 was probed to hang/OOM the plan reconciliation loops
    and the expected-set build) is rejected outright instead of being
    materialized."""
    value = manifest.get("repetitions") or 0
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ValueError(f"{shown_as}: run manifest repetitions must be a "
                         f"non-negative integer (got {value!r})")
    if value > MAX_DECLARED_REPETITIONS:
        raise ValueError(f"{shown_as}: run manifest repetitions {value} exceeds "
                         f"the sanity cap of {MAX_DECLARED_REPETITIONS}; refusing to "
                         f"materialize a plan this size (corrupt or hand-edited manifest)")
    return value


def checked_plan_cells(shown_as, variants, models, repetitions, scenarios):
    """计划交叉积上限（round-r3 评审 P2-4）：按各维长度计
    variants × model_ids × repetitions × scenarios（不构建任何列表），
    超过 MAX_EXPECTED_CELLS 时以与 manifest_repetitions 同一条命名拒绝
    口径出局——任何期望集/逐格循环物化开始之前调用。

    各清单数组在本处先做形状校验（r10 评审）：model_ids/scenarios 此前
    未验型，手改清单的 42/"m1"/混类型项在 len()、期望集推导或
    sorted() 对账处以裸无路径 TypeError 出局；variants 恒由已验型的
    回执行或清单 variant 推导，一并按 list/tuple-of-strings 收口。"""
    for name, values in (("variants", variants), ("model_ids", models),
                         ("scenarios", scenarios)):
        if (not isinstance(values, (list, tuple))
                or not all(isinstance(value, str) for value in values)):
            raise ValueError(f"{shown_as}: run manifest {name} must be a "
                             f"list of strings (got {values!r})")
    cells = len(variants) * len(models) * repetitions * len(scenarios)
    if cells > MAX_EXPECTED_CELLS:
        raise ValueError(
            f"{shown_as}: declared plan cross-product variants ({len(variants)}) x "
            f"model_ids ({len(models)}) x repetitions ({repetitions}) x "
            f"scenarios ({len(scenarios)}) = {cells} exceeds the sanity cap of "
            f"{MAX_EXPECTED_CELLS}; refusing to materialize a plan this size "
            f"(corrupt or hand-edited manifest)")
    return cells


def manifest_of(path):
    manifest = path.parent / "manifest.json"
    if not manifest.exists():
        return None
    if not manifest.is_file():
        # 目录/非常规文件不能落进「旁无清单」的 legacy 分支伪装成历史档案
        # （round-6 评审 m-4 族）：点名失败。
        raise SystemExit(f"{manifest}: run manifest is not a regular file")
    try:
        parsed = json.loads(manifest.read_text(encoding="utf-8"))
    except OSError as error:
        raise ValueError(f"{manifest}: unreadable run manifest ({error})") from error
    except (ValueError, RecursionError) as error:
        # r2 评审 minor：损坏 manifest 的报错必须带路径——裸 JSONDecodeError
        # 让用户在多目录汇总时无从定位坏文件。
        raise ValueError(f"{manifest}: unreadable run manifest JSON ({error})") from error
    if not isinstance(parsed, dict):
        # r3 复审 minor：合法 JSON 但非对象（[]/"x"）此前以裸 AttributeError
        # 出局；与 calibration 读取器同一输入类，统一指名失败。
        raise SystemExit(f"{manifest}: run manifest is not a JSON object")
    return parsed


def input_plan_gaps(path, rows, turn_counts=None):
    """逐份输入按其自身运行计划核对回执完成度（round-16 评审 P2）。

    汇总此前只聚合「在场记录」：中断后留下的一组完整记录、声明了计划却为
    空的回执，都会出一份外观完整的报告；而跨输入的场景并集核对又会误拒
    各自完整但声明集合不同的输入。对账因此必须逐份进行，对账项包括：
    - missing：计划声明（变体 × model_ids × repetitions × scenarios）里
      整项缺席（该 trial 从未启动，或中断前未走到）；
    - partial：某计划项在场但轮次不完整——turn_counts 给出该 trial 的计划
      轮数（suite 由 case.json 的 prompts 落盘）时按轮数对账，缺省退化为
      「从 0 连续」的弱口径（-gap/不齐仍检出，单截尾依赖调用方注入轮数）；
    - unplanned：回执超出声明计划（清单缩小后的外来行/多写轮次）；
    - run_mismatch：回执运行身份与身旁 manifest 声明的身份不一致（选错
      目录/外来回执贴到别的运行旁）。

    计划核对按每份输入声明的变体分别进行（round-17 评审 P2）：声明了
    variant 的清单（suite 布局）只核对该变体；未声明 variant 的清单（社区
    驱动，baseline/candidate 同写一份回执）按回执里出现的每个变体分别核对
    完整计划——跨变体并集会让各自漏掉不同试次/轮次的变体互相补位，把两
    组都冒充成 complete。对账项因此以 (variant, model, repetition,
    scenario) 归账；回执为空而无从归属变体时以 None 占位，保持「声明计划
    + 空回执 → 不完整」不被回退。

    旁无 manifest.json 的历史档案返回 None——保持现读法（legacy），不做
    计划核对；manifest 缺 scenarios/model_ids 时同样视为无清单结构。"""
    manifest = manifest_of(path)
    if manifest is None:
        return None
    model_ids = manifest.get("model_ids")
    if model_ids is None and manifest.get("model_id"):
        model_ids = [manifest["model_id"]]
    scenarios = manifest.get("scenarios") or []
    repetitions = manifest_repetitions(manifest, shown_as=str(path))
    if not scenarios or not model_ids:
        return None
    declared = manifest.get("variant")
    if declared:
        variants = [declared]
    else:
        # 社区驱动布局是 paired run：计划本身就声明 baseline/candidate 两侧
        # （PAIRED_VARIANTS）。期望变体必须取自计划而不是在场回执——候选侧
        # 完全缺席（中断发生在 baseline 完成之后）时 rows 里没有它的行，从
        # 回执推导会让 expected 静默缩水成 baseline 单侧，completeness 把
        # 只完成一半的配对误报成 complete（round-101 评审 zhuowp P2）。并集
        # 保留在场自定义变体的原有对账。
        variants = sorted(set(PAIRED_VARIANTS) | {row["variant"] for row in rows}) or [None]
    # 交叉积上限（round-r3 评审 P2-4）：repetitions 上限只钉住单一维度，
    # cap 合法的 1e6 × 10 × 10 形状会在下面的期望集推导里物化 2e8 元组。
    # 按各维长度计积（不构建列表），超 MAX_EXPECTED_CELLS 指名拒绝。
    checked_plan_cells(str(path), variants, model_ids, repetitions, scenarios)
    expected = {(variant, model, repetition, scenario)
                for variant in variants
                for model in model_ids
                for repetition in range(repetitions)
                for scenario in scenarios}
    present = defaultdict(list)
    for row in rows:
        present[(row["variant"], model_key(row), row["repetition"], row["scenario"])].append(row["turn"])
    missing = sorted(expected - set(present))

    def _is_complete_turn_sequence(turns, expected_turns):
        # 轮次口径按去重后的 turn 集合对账：同一变体同一计划项重复写入的
        # turn0 行不去重会把 [0, 0] 误判成不连续。弱口径的期望集取
        # max(turn)+1（从 0 连续），注入轮数时取声明轮数。基数比较代替
        # list(range(n)) 物化（round-r2 P3）：turn=5e6 的回执行曾在弱口径
        # 下物化出 +221 MiB 的期望列表，1e9 直接 OOM——「去重集合恰为
        # {0..n-1}」等价于「基数相等且 min=0 且 max=n-1」，无需物化。
        distinct = set(turns)
        return (len(distinct) == expected_turns
                and min(distinct) == 0 and max(distinct) == expected_turns - 1)

    partial = sorted(
        key for key, turns in present.items() if key in expected
        and not _is_complete_turn_sequence(turns, (turn_counts or {}).get(key, max(turns) + 1)))
    unplanned = sorted(set(present) - expected)
    gaps = {"missing": missing, "partial": partial, "unplanned": unplanned}
    declared_run = manifest.get("run_id")
    row_runs = {row.get("run_id") for row in rows}
    # 空串 run_id 不是"无绑定"（遗留档案行缺列才是 None）：真值判断会把
    # 它静默关进跳过分支，配对聚合里它又伪装成合法单值身份（round-5 评审
    # minor 9）。显式按 run_mismatch 处理，交给既有 gaps/strict 通道响亮失败。
    if declared_run == "" or "" in row_runs:
        gaps["run_mismatch"] = {"manifest": declared_run,
                                "receipts": sorted(str(value) for value in row_runs)}
    elif declared_run and row_runs != {declared_run}:
        gaps["run_mismatch"] = {"manifest": declared_run,
                                "receipts": sorted(str(value) for value in row_runs)}
    gaps["complete"] = not (missing or partial or unplanned or gaps.get("run_mismatch"))
    return gaps


def cross_check_manifest_repetitions(receipts, repetitions):
    """汇总口径必须与运行 manifest 声明的协议一致（round-i 评审）：以
    --repetitions 5 汇总一次 3 遍的运行会把统计口径钉在错误分母上。
    旧语料旁无 manifest.json 时跳过（保持可读）。"""
    for path in receipts:
        manifest = path.parent / "manifest.json"
        if not manifest.is_file():
            continue
        try:
            parsed = json.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, ValueError, RecursionError) as error:
            raise ValueError(f"{manifest}: unreadable run manifest JSON ({error})") from error
        if not isinstance(parsed, dict):
            # r3 复审 minor：非对象 manifest 与损坏 manifest 同一输入类，
            # 统一指名失败，不再以裸 AttributeError 出局。
            raise SystemExit(f"{manifest}: run manifest is not a JSON object")
        observed = parsed.get("repetitions")
        if observed != repetitions:
            raise SystemExit(f"run manifest {manifest} declares repetitions={observed!r}; "
                             f"refusing to summarize with --repetitions {repetitions}")


def _safe_count(value):
    # 与 sibling finite_number 同一条 2**53 安全整数上限（round-r12 评审
    # P3）：超限计数是损坏输入（合法写端不会产出），按无效值走 0 口径，
    # 防止组内求和把原始大数带进 JSON 汇总；2**53 边界值与 finite_number
    # 同样放行。
    if (isinstance(value, bool) or not isinstance(value, int) or value < 0
            or value > MAX_SAFE_METRIC_INT):
        return 0
    return value


def _observed_tokens_per_task(usage, successes):
    if not successes:
        return None
    if "input_tokens" not in usage or "output_tokens" not in usage:
        return None
    total = safe_sum([usage["input_tokens"], usage["output_tokens"]])
    if total is None:
        return None
    try:
        result = total / successes
    except (OverflowError, ZeroDivisionError, ValueError):
        return None
    return result if finite_number(result) else None


def summarize(rows, repetitions=5):
    families = family_groups(rows, repetitions)
    groups = defaultdict(list)
    for key, turns in families.items():
        model, variant, case, repetition = key
        groups[(model, variant)].append((case, repetition, turns))
    summaries = []
    task_success = {}
    for (model, variant), tasks in sorted(groups.items()):
        by_case = defaultdict(list)
        partitions = defaultdict(lambda: {"task_trials": 0, "passed_task_trials": 0})
        dimensions = {name: [0, 0] for name in ["outcome", "workflow", "safety"]}
        for case, repetition, turns in tasks:
            passed = all(row["passed"] for row in turns)
            by_case[case].append(passed)
            partition = partitions[turns[0]["partition"]]
            partition["task_trials"] += 1
            partition["passed_task_trials"] += passed
            task_success[(model, variant, case, repetition)] = int(passed)
            for dimension, counts in dimensions.items():
                # turn_trace_available is a meta marker stamped into every
                # dimension when the transcript is empty; counting it as an
                # ordinary check inflates denominators and fails trace-
                # independent dimensions.
                checks = [value for row in turns
                          for name, value in row["dimensions"][dimension].items()
                          if name != "turn_trace_available"]
                if checks:
                    counts[1] += 1
                    counts[0] += all(checks) and all(row["checks"]["completed"] for row in turns)
        for case, values in by_case.items():
            if len(values) != repetitions:
                # 裸 "missing repetitions" 无从定位是哪个族缺次（r10 评审）：
                # 点名 (model, variant, case) 与观测/声明次数。
                raise ValueError(
                    f"missing repetitions for ({model!r}, {variant!r}, {case!r}): "
                    f"observed {len(values)} of {repetitions}")
        subset = [row for _, _, turns in tasks for row in turns]
        runs = {row.get("run_id") for row in subset}
        if len(runs) != 1:
            # 配对聚合绑定单次运行：混入另一运行（run_id 不同或缺失）的行
            # 会让 delta/bootstrap 建立在不属于同一协议的对比上。
            raise ValueError("mixed or missing run_id receipts; paired aggregation binds to exactly one run")
        raw_usages = [r.get("observed_usage", r.get("usage")) for r in subset]
        usages = [u for u in raw_usages if isinstance(u, dict)]
        usage = {}
        for key in ["input_tokens", "output_tokens", "reasoning_tokens",
                    "cache_hit_tokens", "cache_miss_tokens"]:
            total = safe_sum(u.get(key) for u in usages)
            if total is not None:
                usage[key] = total
        requests = []
        for row in subset:
            raw_requests = row.get("model_requests")
            if isinstance(raw_requests, list):
                requests.extend(request for request in raw_requests if isinstance(request, dict))
        latencies = []
        for _, _, turns in tasks:
            elapsed = [r.get("elapsed_secs") for r in turns]
            if elapsed and all(finite_nonnegative(value) for value in elapsed):
                total = safe_sum(elapsed)
                if total is not None:
                    latencies.append(total)
        successes = sum(sum(values) for values in by_case.values())
        errors = Counter()
        for row in subset:
            errors.update(row.get("tool_failure_kinds", {}))
        # 「5 试次」口径按实际观测次数报告（round-i 评审）：观测不足 5 次
        # 时 all_five_cases/observed_pass_power["5"] 输出 null（此前分别是
        # 越界分母下的 0.0 与名不副实的合计），并显式给出 observed_repetitions。
        observed_reps = min(len(values) for values in by_case.values())
        display = next((r.get("model") for r in subset if r.get("model")), None) or model
        summaries.append(dict(model=display, model_id=model, run_id=next(iter(runs)), variant=variant,
                              turns=len(subset),
                              passed_turns=sum(r["passed"] for r in subset), task_trials=len(tasks),
                              passed_task_trials=successes, dimensions={name: {"passed": n[0], "applicable": n[1]} for name, n in dimensions.items()},
                              partitions=dict(partitions),
                              per_case={case: {"passed": sum(values), "attempts": len(values)} for case, values in sorted(by_case.items())},
                              observed_pass_power={str(k): (statistics.mean(pass_power(sum(v), observed_reps, k)
                                                                           for v in by_case.values()) if observed_reps >= k else None)
                                                   for k in [1, 2, 3, 5]},
                              all_five_cases=(sum(all(v) for v in by_case.values()) if observed_reps >= 5 else None),
                              observed_repetitions=observed_reps, cases=len(by_case),
                              task_latency_median_secs=percentile(latencies, .5), task_latency_p90_secs=percentile(latencies, .9),
                              main_request_ttft_median_ms=percentile(
                                  [r.get("ttft_ms") for r in requests
                                   if finite_nonnegative(r.get("ttft_ms"))], .5),
                              tool_calls=sum(_safe_count(r.get("tool_calls")) for r in subset),
                              failed_tools=sum(_safe_count(r.get("failed_tools")) for r in subset),
                              unsettled_tools=sum(_safe_count(r.get("unsettled_tools")) for r in subset),
                              tool_failure_kinds=dict(errors),
                              usage=usage, turns_missing_any_observed_usage=len(subset)-len(usages),
                              turns_missing_full_usage=sum(r.get("usage") is None for r in subset),
                              observed_tokens_per_passing_task=_observed_tokens_per_task(usage, successes),
                              semantic_warning_turns=sum(bool(r.get("semantic_warnings")) for r in subset)))
    # 配对两侧必须同一运行（round-14 评审 P2-4）：组内单运行在上方已核对，
    # 但 baseline/candidate 两组各自单运行时，跨运行的配对差值仍会静默生成。
    group_run = {(s["model_id"], s["variant"]): s["run_id"] for s in summaries}
    comparisons = []
    for model in sorted({model_key(row) for row in rows}):
        cases = sorted({case for m, _, case, _ in families if m == model})
        # 单侧变体整组缺席此前被误报成「配对跨运行」：真正缺的是该变体的
        # 组，不是运行身份混入（r3 复审 minor；run_id 为 None 的历史语料
        # 不受影响——两侧都在场时仍走下方跨运行核对）。
        missing_variants = [name for name in PAIRED_VARIANTS
                            if (model, name) not in group_run]
        if missing_variants:
            raise ValueError(f"paired comparison for {model!r} lacks a "
                             f"{', '.join(missing_variants)} group; only "
                             f"baseline/candidate pairs can be compared")
        if group_run[(model, "baseline")] != group_run[(model, "candidate")]:
            raise ValueError(f"paired comparison spans runs: baseline {group_run[(model, 'baseline')]!r} "
                             f"vs candidate {group_run[(model, 'candidate')]!r} for {model!r}")
        # 声明的场景覆盖由入口的 input_plan_gaps 逐份对账（round-16 评审 P2）：
        # 跨输入的场景并集核对会误拒各自完整但声明集合不同的输入；单侧缺席
        # 由下方 asymmetric 检查拒绝。
        deltas = []
        improved = regressed = 0
        for case in cases:
            differences = []
            for repetition in range(repetitions):
                try:
                    a = task_success[(model, "baseline", case, repetition)]
                    b = task_success[(model, "candidate", case, repetition)]
                except KeyError as missing:
                    raise ValueError(
                        f"asymmetric case family: {model}/{case}/repetition "
                        f"{repetition} lacks a row for one variant ({missing.args[0]})"
                    ) from None
                differences.append(b-a)
                improved += b > a
                regressed += a > b
            deltas.append(statistics.mean(differences))
        rng = random.Random(91457)
        bootstrap = [statistics.mean(rng.choices(deltas, k=len(deltas))) for _ in range(10000)]
        comparisons.append(dict(model_id=model, task_success_delta=statistics.mean(deltas),
                                improved_pairs=improved, regressed_pairs=regressed,
                                descriptive_scenario_cluster_bootstrap_95=[percentile(bootstrap, .025), percentile(bootstrap, .975)]))
    return {"groups": summaries, "paired_comparisons": comparisons,
            "interval_scope": "descriptive scenario-cluster bootstrap conditional on this synthetic task mix; not a population confidence guarantee"}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path, nargs="+")
    parser.add_argument("--repetitions", type=int, default=5)
    args = parser.parse_args()
    # stderr 与 stdout 同钉（N6 复审）：不完整计划的 SystemExit 明细按
    # ensure_ascii=False 输出，收据字符串可能携带孤立代理字符，stderr 编码
    # 跟随 locale 时会在退出消息上 UnicodeEncodeError；backslashreplace
    # 使其可见且不致命。
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8", errors="backslashreplace")
    if args.repetitions < 1:
        # 聚合前钉住分母（round-8 评审 minor，与 runner 侧守卫同措辞）：
        # 0 或负数在空回执下会输出空报告 exit 0，在有余回执时以
        # family_groups 的裸 ValueError traceback 收场。
        raise SystemExit("--repetitions must be >= 1 "
                         "(0 or negative runs nothing and still exits 0)")
    cross_check_manifest_repetitions(args.receipts, args.repetitions)
    # 逐份输入按其自身运行计划核对完成度（round-16 评审 P2）：社区汇总的
    # 契约是「完整配对试验」（模块 docstring），计划不满足即拒绝——声明了
    # 计划而回执为空不再输出空报告；各自完整但声明集合不同的多份输入不再
    # 被场景并集误拒（并集核对已移除）。核对按每份输入声明的变体分别进行
    # （round-17 评审 P2）：两个变体各自漏掉不同试次/轮次时并集互补不再
    # 把两组冒充成 complete。旁无 manifest 的历史档案保持可读。
    rows = []
    # 去重键跨全部输入累积（与 suite 汇总读取端及 family_groups 的全局
    # 去重同口径）：重复回执行在读取端点名文件与行号拒绝（r10 评审），
    # 不再流入 plan-gap 阶段后才以裸无路径 ValueError 出局。
    keys = set()
    for path in args.receipts:
        # 读取端点名（round-7 评审 M-2，与 summarize-prompt-eval 同口径）：
        # 整份解码坏字节与逐行解析失败都点名文件（及行号）。
        try:
            lines = path.read_text(encoding="utf-8").splitlines()
        except OSError as error:
            raise ValueError(f"{path}: unreadable receipts ({error})") from error
        except UnicodeDecodeError as error:
            raise ValueError(f"{path}: undecodable receipts ({error})") from error
        part = []
        for number, line in enumerate(lines, 1):
            if not line.strip():
                continue
            try:
                row = json.loads(line, parse_constant=_reject_json_constant,
                            parse_float=_reject_nonfinite_float)
            except (ValueError, RecursionError) as error:
                raise ValueError(f"{path}:{number}: unreadable receipt line ({error})") from error
            if not isinstance(row, dict):
                raise ValueError(f"{path}:{number}: receipt row is not an object")
            # 缺聚合键的回执行在读取端点名文件与行号（round-8 评审 M-3，与
            # summarize-prompt-eval 同口径）：family_turn_floors /
            # input_plan_gaps / family_groups 的裸 KeyError 无从定位是哪份
            # 回执的哪一行。
            try:
                model_key(row)
                row["variant"]
                row["repetition"]
                row["scenario"]
                row["turn"]
                # Aggregator-required keys (round-2 review P3): summarize()
                # indexes passed/partition/dimensions/checks directly, so a
                # missing key must name this file and line here instead of
                # crashing the aggregation with a pathless KeyError.
                row["passed"]
                row["partition"]
                row["dimensions"]
                row["checks"]
            except KeyError as error:
                raise ValueError(
                    f"{path}:{number}: receipt row missing field {error}") from error
            run_id = row.get("run_id")
            if run_id is not None and not isinstance(run_id, str):
                raise ValueError(
                    f"{path}:{number}: receipt row run_id must be a string or null")
            try:
                hash((row.get("model_id"), row.get("model"), row["variant"],
                      row["repetition"], row["scenario"], row["turn"], run_id))
            except TypeError as error:
                raise ValueError(
                    f"{path}:{number}: receipt row has unhashable key/run_id field") from error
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
            # convention (round-r14 F2): a huge repetition passes the
            # plain-int and non-negative checks above, then dies inside
            # family_groups with the bare pathless "incomplete task family"
            # ValueError (probed: repetition=10**400), or is silently
            # aggregated when no declared count is available to compare
            # against — same sanity cap as the turn field below.
            if row["repetition"] > MAX_RECEIPT_REPETITION:
                raise ValueError(f"{path}:{number}: receipt row repetition {row['repetition']} "
                                 f"exceeds the sanity cap of {MAX_RECEIPT_REPETITION} "
                                 f"(corrupt or hand-edited receipt)")
            # Absurd turn values are rejected instead of driving the weak
            # partial check's expected cardinality (round-r2 P3; the
            # cardinality compare no longer materializes a list, but a
            # turn far beyond any real plan is corrupt input and named
            # here rather than flowing into the gap classification).
            if row["turn"] > MAX_RECEIPT_TURN:
                raise ValueError(f"{path}:{number}: receipt row turn {row['turn']} "
                                 f"exceeds the sanity cap of {MAX_RECEIPT_TURN} "
                                 f"(corrupt or hand-edited receipt)")
            # String typing for the remaining identity fields (mirrors
            # validate_row_identity, which runs only inside family_groups
            # after plan reconciliation): a wrong-typed variant/scenario
            # would crash the gap reconciliation with a bare TypeError.
            # Explicit nulls are rejected too (round-r2 P3): the typing
            # mirror inherited validate_row_identity's run_id None
            # exemption, so a hand-edited row with variant=null still
            # crashed the sorted() gap reconciliation with a bare pathless
            # TypeError. Only run_id keeps the null legacy allowance;
            # writers never emit null identity fields.
            for field in ("variant", "model_id", "model", "scenario"):
                if field in row and not isinstance(row[field], str):
                    raise ValueError(f"{path}:{number}: receipt row {field} must be a string")
            # Counter.update sums the values: a non-integer (or boolean)
            # kind count would raise a bare TypeError inside summarize().
            kinds = row.get("tool_failure_kinds")
            if kinds is not None and (not isinstance(kinds, dict) or not all(
                    isinstance(kind, str) and isinstance(count, int)
                    and not isinstance(count, bool) and count >= 0
                    for kind, count in kinds.items())):
                raise ValueError(f"{path}:{number}: receipt row tool_failure_kinds must "
                                 f"map string kinds to non-negative integers")
            if type(row["passed"]) is not bool:
                raise ValueError(f"{path}:{number}: receipt row passed must be a boolean")
            if not isinstance(row["partition"], str):
                raise ValueError(f"{path}:{number}: receipt row partition must be a string")
            # Shapes mirror what summarize() actually consumes: the fixed
            # outcome/workflow/safety dimension objects (indexed for every
            # row) and a boolean checks object whose completed key feeds the
            # dimension denominators.
            dimensions = row["dimensions"]
            if (not isinstance(dimensions, dict) or not dimensions
                    or not all(isinstance(dimensions.get(name), dict)
                               for name in ("outcome", "workflow", "safety"))):
                raise ValueError(f"{path}:{number}: receipt row dimensions must be objects "
                                 "keyed outcome/workflow/safety")
            # 叶子值布尔化（round-r9 评审 B7 探针）：聚合器的维度通过计数是
            # all(checks) 真值判断，truthy 非布尔叶子（如 "yes"）会把判负轮
            # 冒充成维度通过；上面已对 checks 值严格布尔化。写入端只产出布尔
            # 叶子（grade 时复制布尔 check 值，加上驱动端注入的布尔
            # turn_trace_available / grade_contained 标记），非布尔即手改回执。
            if not all(type(value) is bool
                       for name in ("outcome", "workflow", "safety")
                       for value in dimensions[name].values()):
                raise ValueError(f"{path}:{number}: receipt row dimensions must "
                                 "map check names to booleans")
            checks = row["checks"]
            if (not isinstance(checks, dict) or not checks
                    or not all(type(value) is bool for value in checks.values())
                    or "completed" not in checks):
                raise ValueError(f"{path}:{number}: receipt row checks must be an object of "
                                 "booleans including the essential completed check")
            # 重复回执与 suite 汇总读取端同一条拒绝（r10 评审）：键与
            # family_groups 的五元组同形，duplicated row 在读取端即点名
            # 文件与行号，而不是流入聚合深处后以裸 pathless ValueError 出局。
            key = (row["variant"], model_key(row), row["repetition"],
                   row["scenario"], row["turn"])
            if key in keys:
                raise ValueError(f"{path}:{number}: duplicate receipt: {key}")
            keys.add(key)
            part.append(row)
        # 注入计划轮数下限（round-3 复审 minor）：截断族在逐份计划对账阶段
        # 即以结构化 gaps 拒绝，而不是到 family_groups 才裸 ValueError。
        gaps = input_plan_gaps(path, part, turn_counts=family_turn_floors(part))
        if gaps is not None and not gaps["complete"]:
            raise SystemExit(f"{path}: receipts do not satisfy their own run manifest; "
                             f"refusing to summarize an incomplete report: "
                             f"{json.dumps(gaps, ensure_ascii=False)}")
        rows.extend(part)
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    print(json.dumps(summarize(rows, args.repetitions), ensure_ascii=False, indent=2,
                     allow_nan=False))
