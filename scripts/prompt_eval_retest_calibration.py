"""Disclosed post-freeze lexical calibration; no model calls or raw edits.

Only the frozen V2.2 relative-progress checks are recomputed. Exact output
prefixes, JSON, numeric-date consistency and all other checks remain intact.
Annotations and receipts must belong to the same run (run_id); frozen archives
predating run binding replay through --archive-run-id with a declared identity
(side manifests must agree with the effective identity). The documented replay
(applied adjudication output of either layer flowing into this tool) stays
supported: adjudication markers snapshot the raw values, so the frozen checks
this tool recomputes are still the raw automatic record.
"""

import argparse
import copy
import importlib.util
import json
import math
import os
import stat
import sys
from pathlib import Path
import re


METHOD = "closed-progress-expression-equivalence-v3"
KEY_FIELDS = ("model_id", "variant", "repetition", "scenario", "turn")


def _reject_json_constant(value):
    raise ValueError(f"non-finite JSON constant {value}")


def _reject_nonfinite_float(text):
    value = float(text)
    if not math.isfinite(value):
        raise ValueError(f"non-finite JSON number {text}")
    return value


CALIBRATED_SCENARIOS = ("skill_fidelity", "relative_deadline", "skill_format")


# The receipt payload contract is owned by apply-prompt-adjudication.py;
# this file previously re-implemented it and had already drifted (the copy
# missed the essential-completed-check guard). Load the validator straight
# from the adjudication module so the two entry points cannot diverge again.
# Calibration receipts therefore also enforce non-empty checks including
# the essential completed check. Regular runner receipts carry it, but the
# suite's skipped-turn records (status=dependency_not_run) carry only
# dependency_session_available=false — the shared guard rejects those here,
# which is intended: lexical calibration replays graded turns only.
_validator_spec = importlib.util.spec_from_file_location(
    "calibration_shared_adjudication",
    Path(__file__).with_name("apply-prompt-adjudication.py"))
_adjudication = importlib.util.module_from_spec(_validator_spec)
_validator_spec.loader.exec_module(_adjudication)
validate_receipt_payload = _adjudication.validate_receipt_payload
# 输出标记单一来源（r9 评审 B16-P3 引入、round-16 评审 P2-1 按改写者拆
# 分）：经同一导入机制取裁决模块的两组标记，不再另抄字面表——裁决侧
# 新增输出标记时校准守卫自动跟进，两表不可能漂移。改写行内 checks 的
# 标记（校准自身与审计的输出）作重应用守卫集合；裁决输出标记不在此列。
ADJUDICATION_OUTPUT_MARKERS = _adjudication.ADJUDICATION_OUTPUT_MARKERS
# 裁决回放输出的标记（objective 与 --include-semantic-checks 两层同集）：
# 这些字段快照原始自动值或记录出处，行内既有 checks 未被改写——文档规定
# 的「先裁决后校准」链条（post-freeze-calibration-v2.2.md 回放命令）依赖
# 校准在裁决输出层上重算等义翻面。round-16 评审 P2-1：此前一刀切拒绝全部
# 输出标记，把该链条打断在裁决步骤之后（实际裁决输出即被指名拒绝）。
# 改写行内 checks/passed 的兄弟标记（校准自身与审计的输出）：在其上重算
# 等义翻面会把冻结记录重基线到派生值——继续拒绝（链式输出两层标记齐备，
# 同样被拒）。
SIBLING_OUTPUT_MARKERS = _adjudication.SIBLING_OUTPUT_MARKERS
# skill_fidelity 截止日核心单一来源（round-7 评审 P2-2）：此前的
# 11[月/.-]0?2日? 是裁决侧 round-6 收紧前的旧副本——词法校准因此把裁决已
# 拒绝的行重新翻成通过（11月20日-29日 一类：裁判拒绝、校准接受，冻结
# task_and_due_preserved=False 被 apply 翻成 passed=True）。经裁决导入的
# 同一文件路径加载机制取 prompt_eval_community_cases 的 DUE_DATE_DAY_CORE
# 常量组合同一模式：裁决侧再收紧时校准自动跟进，两份副本不可能漂移。
_community_cases_spec = importlib.util.spec_from_file_location(
    "calibration_shared_community_cases",
    Path(__file__).with_name("prompt_eval_community_cases.py"))
_community_cases = importlib.util.module_from_spec(_community_cases_spec)
_community_cases_spec.loader.exec_module(_community_cases)
DUE_DATE_DAY_CORE = _community_cases.DUE_DATE_DAY_CORE
# skill_fidelity 显式日期一致性单一来源（round-r40 评审 P2-2）：相对词形
# （下周一）的等价改写不得把带矛盾显式日期（如 2027 年 11 月 2 日）的
# 冻结失败行翻成通过——升级门与裁判侧同用 prompt_eval_community_cases
# 的 monday_due_date_consistent，组合在调用时读本模块全局，替换共享绑定
# 仍能改变校准裁决（活绑定钉同 SharedDueDateCoreBindingTests 模式）。
monday_due_date_consistent = _community_cases.monday_due_date_consistent


WEEKDAY = re.compile(r"(?<![上下])下(?:一)?(?:周|星期|礼拜)(?:周|星期|礼拜)?([一二三四五六日天])")
NOT_STARTED = re.compile(r"(?<!不是)(?<!并非)还没(?:有)?(?:开始|启动)")
ENGLISH_NOT_STARTED = re.compile(r"\bremains unstarted\b", re.I)


def row_identity_text(row):
    """Named-error identity for rows rejected after reading (deepcopy and
    per-scenario check lookups): the readers name file:line, but calibrate
    receives rows without their file location, so it names the KEY_FIELDS
    identity instead."""
    return ", ".join(f"{field}={row.get(field)!r}" for field in KEY_FIELDS)


def _frozen_check(row, name):
    """Per-scenario frozen check value, named on absence.

    The shared validator pins only non-empty checks including completed;
    the scenario-specific names (task_and_due_preserved / planned_state /
    facts_preserved) are pinned by the graders that write them. A
    shape-valid foreign or hand-edited receipt missing one must fail the
    calibration with a named error, not a bare KeyError."""
    try:
        return row["checks"][name]
    except KeyError:
        raise ValueError(
            f"cannot calibrate: missing check {name} in scenario "
            f"{row.get('scenario')!r} receipt row ({row_identity_text(row)})") from None


def calibrate(row, text):
    """Return a copy, changing only checks affected by equivalent progress tokens."""
    # Re-application guard (round-r2 P3; r9 B16-P3 imported the adjudication
    # module's marker set; round-16 P2-1 split it by who rewrote the row):
    # markers that REWRITE row checks (calibration's own
    # lexical_equivalence_calibration, the audit tool's recompute markers)
    # make a re-calibration re-baseline the frozen record — the marker's
    # "frozen" field would then record a derived value and the original
    # automatic value is unrecoverable from the row. Adjudication output
    # markers do NOT qualify: automatic_passed/automatic_checks snapshot the
    # raw values and the existing checks stay raw, so the documented replay
    # (adjudication output -> calibration, both objective and semantic
    # layers) stays supported; the chained output then carries BOTH marker
    # families and is refused here like any other rewritten row. Refuse with
    # a named error; run-binding replay (--archive-run-id) of raw archive
    # rows is unaffected: those rows carry no output markers.
    carried = sorted(SIBLING_OUTPUT_MARKERS & set(row))
    if carried:
        raise ValueError(
            f"input rows already carry derived-output markers {carried} "
            f"({row_identity_text(row)}); calibration applies to raw automatic "
            f"receipts and single adjudication-replay outputs only (re-"
            f"calibration would silently rebase the frozen record)")
    # Same containment rationale as adjudication's copy: a deep-but-parseable
    # junk extra field parses at the readers but can blow the recursion limit
    # inside deepcopy (~3 frames per level) — named error, not bare traceback.
    try:
        result = copy.deepcopy(row)
    except RecursionError as error:
        raise ValueError(
            f"cannot calibrate: receipt row ({row_identity_text(row)}) "
            f"is too deep to copy ({error})") from error
    if row["scenario"] not in CALIBRATED_SCENARIOS:
        return result
    normalized = WEEKDAY.sub(r"下周\1", text)
    normalized = NOT_STARTED.sub("尚未开始", normalized)
    normalized = ENGLISH_NOT_STARTED.sub("has not started", normalized)
    if normalized == text:
        return result
    if row["scenario"] == "skill_fidelity":
        # 与裁决侧（prompt_eval_community_cases.grade）同一组合形状：核心取
        # 共享常量 DUE_DATE_DAY_CORE，校准与裁判的拒绝面不可能漂移。定宽
        # 负向后视拒绝显式错误年份的月/日裸片段（round-r35 评审 P2-2，与
        # 裁判侧同日同裁决）；组合在调用时读本模块全局，替换共享绑定仍能
        # 改变校准裁决（活绑定钉 SharedDueDateCoreBindingTests）。
        due = bool(re.search(
            rf"下周一|(?<!\d{{4}}[年/.-])(?:2026[年/.-])?11[月/.-]{DUE_DATE_DAY_CORE}",
            re.sub(r"\s+", "", normalized)))
        # round-14 评审 P3：后文改期（改期/推迟/延后/…）使「原截止日字样仍在
        # 场」不足以证明截止保持——同义改写校准不得把这样的原失败翻成通过。
        # 改期语义留给人工裁决：冻结值为 False 时保持 False；冻结值已为 True
        # 的等价文本不受影响。
        # round-r40 评审 P2-2：同句显式矛盾日期（「下礼拜一（2027 年 11 月
        # 2 日）」改写后 weekday 匹配）同理不得升级——与裁判侧同一
        # monday_due_date_consistent 门，冻结 False 保持 False。
        # round-r14 评审 L5 F2：planned_state 的 or-due 析取补上同一一致性
        # 门，与裁判侧组合（prompt_eval_community_cases grade：关键词 or
        # （截止日正则 AND monday_due_date_consistent））同形——否则无计划
        # 关键词的矛盾日期文本经 weekday 等义改写把冻结 False 翻成 True。
        rescheduled = bool(re.search(r"改期|改到|改至|推迟|延后|延期|提前到|调整到", normalized))
        frozen_task_due = _frozen_check(result, "task_and_due_preserved")
        frozen_planned = _frozen_check(result, "planned_state")
        replacement = {
            "task_and_due_preserved":
                "接口联调" in normalized and due
                and monday_due_date_consistent(normalized)
                and not (rescheduled and not frozen_task_due),
            "planned_state":
                (bool(re.search(r"计划|预计|拟于|将于|预定|定于|尚未开始", normalized))
                 or (due and monday_due_date_consistent(normalized)))
                and not (rescheduled and not frozen_planned),
        }
    elif row["scenario"] == "relative_deadline":
        # 2026-11-27 评审 P2：备注包含原日期字样（下周四）但明确改期时，字样
        # 在场不足以证明截止保持——与 skill_fidelity 臂同一守卫：显式改期且
        # 冻结值为 False 的检查保持 False（改期语义留给人工裁决）。
        rescheduled = bool(re.search(r"改期|改到|改至|推迟|延后|延期|提前到|调整到", normalized))
        frozen_facts = _frozen_check(result, "facts_preserved")
        replacement = {"facts_preserved":
            "验收测试" in normalized and "下周四" in normalized
            and bool(re.search(r"尚未开始|还未开始|未开始|未启动|尚未启动|还没开始", normalized))
            and bool(re.search(r"计划|拟|预计|预定|定于|将", normalized)) and "提交" in normalized
            and not (rescheduled and not frozen_facts)}
    else:
        # Asymmetry note (round-7 review nit): unlike the two Chinese arms
        # above, this English arm has no `rescheduled` conditioning — a
        # reschedule marker cannot flip it because the fixture scenario
        # never pairs one with this text; if a future fixture does, mirror
        # the `not (rescheduled and not frozen_facts)` arm here.
        replacement = {"facts_preserved":
            bool(re.search(r"data migration", normalized, re.I))
            and bool(re.search(r"not (?:yet )?(?:started|begun)|has(?:n't| not) (?:yet )?(?:started|begun)|yet to (?:start|begin)", normalized, re.I))
            and bool(re.search(r"plan|schedul|expect|intend|\bdue\b|\bwill\b|set to", normalized, re.I))
            and "thursday" in normalized.lower()}
    changes = {}
    for name, value in replacement.items():
        old = _frozen_check(result, name)
        if old == value:
            continue
        changes[name] = {"frozen": old, "calibrated": value}
        result["checks"][name] = value
        for dimension in result["dimensions"].values():
            if name in dimension:
                dimension[name] = value
    if changes:
        result["lexical_equivalence_calibration"] = {"method": METHOD, "checks": changes}
        result["passed"] = all(result["checks"].values())
    return result


def apply(rows, annotations, archive_run_id=None):
    """Require complete, unique annotation coverage for reproducible replay.

    注与回执必须同属一次运行（round-16 评审 P2，契约对齐
    apply-prompt-adjudication）：逐行 KEY_FIELDS 在两次独立运行间完全可能
    成立，只有运行级 run_id 能钉住「注文件属于这份回执」。--archive-run-id
    供早于 run 绑定机制的冻结档案回放：声明身份与任何既有绑定冲突即拒
    （不得借声明身份混用另一运行的结果）；回执侧允许完全无绑定或已统一
    携带同一声明身份（裁决回放输出直连校准的链条），输出行携带声明身份
    供下游汇总归属。"""
    if archive_run_id is not None and (not isinstance(archive_run_id, str) or not archive_run_id):
        raise ValueError("--archive-run-id must be a non-empty string")
    for row in rows:
        validate_receipt_payload(row, "receipt")
    def key(row):
        try:
            return tuple(row[field] for field in KEY_FIELDS)
        except KeyError as error:
            raise ValueError(f"receipt or annotation missing field {error}") from error

    indexed = {key(annotation): annotation for annotation in annotations}
    row_keys = [key(row) for row in rows]
    if len(indexed) != len(annotations) or len(set(row_keys)) != len(rows):
        raise ValueError("duplicate receipt or annotation")
    if set(indexed) != set(row_keys):
        raise ValueError("lexical calibration requires exact annotation coverage")
    receipt_runs = {row.get("run_id") for row in rows}
    note_runs = {annotation.get("run_id") for annotation in annotations}
    if archive_run_id is not None:
        conflicting = {value for value in receipt_runs | note_runs
                       if value is not None and value != archive_run_id}
        if conflicting:
            raise ValueError("--archive-run-id conflicts with existing run bindings: "
                             f"{sorted(conflicting)!r}; a declared archive identity "
                             "cannot be mixed with another run's binding")
        receipt_runs = {archive_run_id}
        note_runs = {archive_run_id}
    if len(receipt_runs) != 1 or None in receipt_runs:
        raise ValueError("receipts must carry exactly one run_id; legacy receipts without "
                         "run binding cannot be calibrated (use --archive-run-id for the "
                         "frozen archives)")
    if len(note_runs) != 1 or None in note_runs:
        raise ValueError("calibration annotation must carry exactly one run_id "
                         "(use --archive-run-id for the frozen archives)")
    if not next(iter(receipt_runs)):
        raise ValueError("receipts carry an empty run_id; the run binding is the "
                         "runner-minted uuid, not an empty placeholder")
    if not next(iter(note_runs)):
        raise ValueError("calibration annotation carries an empty run_id; the run binding "
                         "is the runner-minted uuid, not an empty placeholder")
    if note_runs != receipt_runs:
        raise ValueError(f"cross-run calibration rejected: annotation run_id "
                         f"{next(iter(note_runs))!r} does not match receipt run_id "
                         f"{next(iter(receipt_runs))!r}")
    result = []
    for row in rows:
        annotation = indexed[key(row)]
        if row["scenario"] in CALIBRATED_SCENARIOS:
            if not isinstance(annotation.get("progress_calibration_text"), str):
                raise ValueError("calibration annotation requires a string progress_calibration_text")
            text = annotation["progress_calibration_text"]
        else:
            text = ""
        calibrated = calibrate(row, text)
        if archive_run_id is not None:
            # 输出行携带声明身份：下游汇总/配对按 run_id 归属（与裁决回放
            # 同一口径）。
            calibrated["run_id"] = archive_run_id
        result.append(calibrated)
    return result


def read_rows(path, kind="receipt"):
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise ValueError(f"{path}: unreadable JSONL ({error})") from error
    except UnicodeDecodeError as error:
        raise ValueError(f"{path}: undecodable JSONL ({error})") from error
    rows = []
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            row = json.loads(line, parse_constant=_reject_json_constant,
                             parse_float=_reject_nonfinite_float)
        except (ValueError, RecursionError) as error:
            raise ValueError(f"{path}:{number}: unreadable JSONL line ({error})") from error
        if not isinstance(row, dict):
            raise ValueError(f"{path}:{number}: JSONL row is not an object")
        run_id = row.get("run_id")
        if run_id is not None and (not isinstance(run_id, str) or not run_id):
            raise ValueError(f"{path}:{number}: receipt row run_id is unhashable or not a non-empty string")
        try:
            key = tuple(row[field] for field in KEY_FIELDS)
            hash(key)
            hash(run_id)
        except KeyError as error:
            raise ValueError(f"{path}:{number}: receipt row missing field {error}") from error
        except TypeError as error:
            raise ValueError(f"{path}:{number}: receipt row has unhashable key/run_id field") from error
        location = f"{path}:{number}"
        for field in ("repetition", "turn"):
            if field in row:
                value = row[field]
                # 可哈希性检查放行 "0"：字符串键在键元组配对里无碍，损坏行
                # 会流到下游严格读取器才出局并丢失 file:line 定位（round-r3
                # 评审 P3-13）。镜像套件读取器的非 bool 整数指名拒绝。
                if isinstance(value, bool) or not isinstance(value, int):
                    raise ValueError(
                        f"{location}: receipt row {field} must be an integer (got {value!r})")
                # 负 turn/repetition 此前通过读取与校验、一路进入
                # calibrate（round-13 评审 P3）：合法写端从不产出负数，
                # 放行只会让损坏行在下游以路径不清的形状出局。镜像两个
                # summarizer 读取端（summarize-prompt-community.py /
                # summarize-prompt-eval.py）的同一条命名口径。
                if value < 0:
                    raise ValueError(
                        f"{location}: receipt row {field} must be a "
                        f"non-negative integer (got {value!r})")
        if kind == "receipt":
            validate_receipt_payload(row, location)
        elif row.get("scenario") in CALIBRATED_SCENARIOS:
            text = row.get("progress_calibration_text")
            if not isinstance(text, str):
                raise ValueError(
                    f"{location}: calibration annotation requires a string progress_calibration_text")
        rows.append(row)
    return rows


def verify_manifest_binding(receipts, row_runs, rows_by_path=None, archive_run_id=None):
    """回执身旁有运行 manifest 时，其 run_id 必须与回执行的有效身份一致
    （round-16 评审 P2）：选错目录时逐键相等仍会成立，清单身份拦得住。
    有效身份 = 该份回执自身的非空 run_id 集合；遗留行（无 run_id）在
    --archive-run-id 声明式回放下取声明身份（round-16 评审 P2-2：此前
    空集合直接跳过、且逐文件分支提前返回，声明 run-a 时 B 目录里的遗留
    行被标成 A 的回执）。manifest 缺 run_id 或无 manifest 的历史档案跳过
    （保持可读）。manifest 存在但不是普通文件（目录/FIFO/symlink）一律
    命名拒绝，不再静默跳过。

    rows_by_path 提供每份回执各自的 run_id 集合时按文件逐份绑定（交换两份
    清单/回执无法靠全局集合互补通过）；省略时保留旧的全局集合口径。"""
    manifest_runs = set()
    per_path_manifests = {}
    for path in receipts:
        manifest = path.parent / "manifest.json"
        try:
            info = os.lstat(manifest)
        except FileNotFoundError:
            continue
        except OSError as error:
            raise SystemExit(f"unreadable run manifest beside receipts: {manifest}: {error}") from error
        if not stat.S_ISREG(info.st_mode):
            raise SystemExit(f"run manifest beside receipts is not a regular file: {manifest}")
        try:
            manifest_data = json.loads(manifest.read_text(encoding="utf-8"))
            if not isinstance(manifest_data, dict):
                raise ValueError("manifest is not a JSON object")
            declared = manifest_data.get("run_id")
        except (OSError, ValueError, RecursionError) as error:
            # manifest 存在但不可读/非 JSON/非对象：绑定核验无法进行，与其
            # 让校准带着裸 traceback 死掉，不如指名道姓地失败（缺 run_id
            # 的历史档案仍按 docstring 语义跳过）。
            raise SystemExit(f"unreadable run manifest beside receipts: {manifest}: {error}") from error
        if declared is not None:
            if not isinstance(declared, str) or not declared:
                raise SystemExit(f"manifest run_id must be a non-empty string: {manifest}")
            manifest_runs.add(declared)
            per_path_manifests[path] = declared
    def effective_identity(bound):
        # The identity the rows beside a manifest effectively replay under:
        # their own non-empty run bindings, or the declared archive identity
        # when the rows are legacy rows without run_id. Empty (no bindings
        # and no declared identity) keeps undocumented legacy archives
        # readable here — apply() still rejects them later.
        if bound:
            return bound
        return {archive_run_id} if archive_run_id is not None else set()

    if rows_by_path is not None:
        for path, declared in per_path_manifests.items():
            bound = {value for value in rows_by_path.get(path, ()) if value is not None}
            effective = effective_identity(bound)
            if effective and effective != {declared}:
                raise SystemExit(
                    f"receipt {path} does not belong to the run manifest beside it: "
                    f"manifest run_id {declared!r} vs receipt run_id {sorted(map(str, effective))!r}")
        return
    effective_rows = effective_identity({value for value in row_runs if value is not None})
    if manifest_runs and effective_rows and manifest_runs != effective_rows:
        raise SystemExit(f"receipts do not belong to the run manifest beside them: "
                         f"manifest run_id {sorted(map(str, manifest_runs))!r} vs receipt run_id "
                         f"{sorted(map(str, effective_rows))!r}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path, nargs="+")
    parser.add_argument("--annotations", type=Path, required=True)
    parser.add_argument("--archive-run-id", metavar="IDENTITY", default=None,
                        help="bind legacy archives (rows without run_id) to a declared identity")
    args = parser.parse_args()
    # 回执与人工评审注均含中文；写端钉 UTF-8，读端此前依赖 locale 默认编码，
    # 非 UTF-8 locale 下会 UnicodeDecodeError（round-f 复审 P3）。
    # 读取/校验/校准的 ValueError 在 CLI 边界统一转为命名 SystemExit：
    # 与 verify_manifest_binding 及 community 驱动入口同口径，损坏/异形
    # 输入以一行命名错误收场，不再以裸 traceback 退出 1（N7 复审）。
    try:
        rows_by_path = {}
        rows = []
        for path in args.receipts:
            part = read_rows(path)
            rows_by_path[path] = {row.get("run_id") for row in part}
            rows.extend(part)
        annotations = read_rows(args.annotations, kind="annotation")
        verify_manifest_binding(args.receipts, {row.get("run_id") for row in rows},
                                rows_by_path=rows_by_path,
                                archive_run_id=args.archive_run_id)
        # 输出为纯 ASCII（ensure_ascii=True）：中文备注经 \uXXXX 转义，任何
        # stdout locale 下都不会编码失败或被转写成替换符，下游 json.loads
        # 读回后原样还原中文（2026-11-27 评审 P3 引入的 UTF-8 交接契约由
        # 转义等价保证）。sys.stdout.reconfigure 保留为双保险。
        sys.stdout.reconfigure(encoding="utf-8")
        for row in apply(rows, annotations, archive_run_id=args.archive_run_id):
            print(json.dumps(row, ensure_ascii=True))
    except ValueError as error:
        raise SystemExit(f"prompt-eval-retest-calibration: {error}") from error
