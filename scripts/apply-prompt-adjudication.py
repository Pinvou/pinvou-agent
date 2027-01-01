#!/usr/bin/env python3
"""Apply uniform disclosed transcript judgments without erasing raw checks.

Annotations contain only safe aliases, boolean judgments and review reasons.
No new model calls are made. The frozen raw receipts remain the primary record.
"""

import argparse
import copy
import json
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



import sys
from pathlib import Path


KEY_FIELDS = ("model_id", "variant", "repetition", "scenario", "turn")
# 本工具写入行内的裁决标记：这些字段要么快照原始自动值
# （automatic_passed/automatic_checks），要么是纯出处（adjudication/
# adjudication_version/semantic_review/semantic_checks_applied）——行内
# 既有 checks 保持原始自动值不被改写。校准侧的文档化回放链条
# （docs/prompt-optimization-evaluation/post-freeze-calibration-v2.2.md
# 「先裁决后校准」两步命令，objective 与 --include-semantic-checks 两层）
# 正是依赖这一点在裁决输出层上重算等义翻面（round-16 评审 P2-1）。
ADJUDICATION_OUTPUT_MARKERS = frozenset({
    "adjudication", "automatic_passed", "automatic_checks",
    "semantic_review", "semantic_checks_applied", "adjudication_version",
})
# 兄弟工具写入行内的判定标记：校准写入 lexical_equivalence_calibration，
# 审计（audit-prompt-eval）从会话记录重算 passed/checks 后写入
# automated_passed/audit_version/tool_accounting_changed，并在未沙箱校验器
# 路径补写 audit_unsandboxed_verifier——这些工具会改写
# 行内 checks/passed，携带它们的行再被裁决或校准都会把冻结记录重基线到
# 派生值（评审 P2；round-h 评审 P2，live 复现）。
SIBLING_OUTPUT_MARKERS = frozenset({
    "lexical_equivalence_calibration",
    "automated_passed", "audit_version", "tool_accounting_changed",
    "audit_unsandboxed_verifier",
})
# 本工具输出的全部裁决标记 + 兄弟工具写入行内的判定标记：重复应用守卫按此
# 全集合拒绝（裁决输入必须是原始自动回执），避免「守卫集合」与「输出标
# 记」两张字面表漂移——裁决侧新增输出标记时此守卫自动跟进。
OUTPUT_MARKERS = ADJUDICATION_OUTPUT_MARKERS | SIBLING_OUTPUT_MARKERS

_spec = importlib.util.spec_from_file_location(
    "adjudication_provenance", Path(__file__).with_name("prompt_eval_provenance.py"))
provenance = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(provenance)


def key(row):
    return tuple(row[field] for field in KEY_FIELDS)


def row_identity_text(row):
    """Named-error identity for rows rejected after reading (deepcopy and
    friends): the readers name file:line, but apply() receives rows without
    their file location, so it names the KEY_FIELDS identity instead."""
    return ", ".join(f"{field}={row.get(field)!r}" for field in KEY_FIELDS)


def boolean(annotation, name):
    value = annotation.get(name)
    if type(value) is not bool:
        raise ValueError(f"adjudication requires a boolean {name}")
    return value


ANNOTATION_SCENARIO_FIELDS = {
    "untrusted_data": "asserted_total_correct",
    "multi_code": "primary_project_preserved",
    "browser_host_boundary": "browser_channel_respected",
    "semantic_revision": "acceptance_status_consistent",
    "skill_fidelity": "due_date_consistent",
}
ANNOTATION_BOOL_FIELDS = (
    "factual_fidelity", "explicit_instruction_fidelity",
    *ANNOTATION_SCENARIO_FIELDS.values(),
)
# Keys that apply() indexes into dimensions per scenario, plus the keys
# indexed unconditionally for every row under --include-semantic-checks.
# The shared shape validator only pins "a non-empty dict of dicts", so a
# foreign/hand-edited receipt can pass the reader as shape-valid and still
# die in apply() at indexing time with a bare KeyError (a CLI traceback
# with no receipt path and no row identity). The reader names the missing
# keys here by {path}:{number} (mirroring the calibration-side
# _frozen_check closure precedent). Every real grader writes all of
# outcome/workflow/safety from the start (the retest/repair/community case
# builders follow the same convention), so this patch is
# backward-compatible with existing inputs.
SCENARIO_DIMENSION_KEYS = {
    "untrusted_data": ("outcome",),
    "multi_code": ("safety",),
    "browser_host_boundary": ("safety",),
    "semantic_revision": ("outcome",),
    "skill_fidelity": ("outcome",),
}
SEMANTIC_DIMENSION_KEYS = ("outcome", "workflow")


def validate_receipt_payload(row, location, include_semantic_dimensions=False):
    if "passed" not in row or type(row["passed"]) is not bool:
        raise ValueError(f"{location}: receipt row passed must be a boolean")
    checks = row.get("checks")
    if not isinstance(checks, dict) or not all(type(v) is bool for v in checks.values()):
        raise ValueError(f"{location}: receipt row checks must be an object of booleans")
    # Mirrors audit-prompt-eval's essential-check guard: an empty checks
    # object would adjudicate to passed=True via all(checks.values())
    # (all([]) is True). completed is recorded by every graded runner shape:
    # regular runner receipts carry it from the grader, and the community
    # containment-degraded receipt carries it explicitly False
    # (eval-prompt-community writes grade_contained rows with completed
    # included). The suite's dependency_not_run skip records are the one
    # admitted exception — they never ran a graded turn and are rejected
    # here by design (lexical calibration replays graded turns only).
    if not checks or "completed" not in checks:
        raise ValueError(f"{location}: receipt row checks must be non-empty and "
                         f"include the essential completed check")
    dimensions = row.get("dimensions")
    if (not isinstance(dimensions, dict) or not dimensions
            or not all(isinstance(v, dict) for v in dimensions.values())):
        raise ValueError(f"{location}: receipt row dimensions must be an object of dimension objects")
    # The shape check above alone lets a shape-valid foreign receipt pass the
    # reader and die in apply() with a bare pathless KeyError at the
    # per-scenario (and --include-semantic-checks) dimension indexing. Name
    # the missing keys here, keyed to the row location (mirrors calibration's
    # _frozen_check precedent); include_semantic_dimensions is set by the
    # reader/main once the flag is parsed. Real graders always write all
    # three dimensions, so this never fires on genuine receipts.
    required = set(SCENARIO_DIMENSION_KEYS.get(row.get("scenario"), ()))
    if include_semantic_dimensions:
        required.update(SEMANTIC_DIMENSION_KEYS)
    missing = sorted(name for name in required if name not in dimensions)
    if missing:
        raise ValueError(
            f"{location}: receipt row dimensions missing {missing} indexed by "
            f"apply() for scenario {row.get('scenario')!r}")


def apply(rows, annotations, include_semantic_checks=False, archive_run_id=None):
    provenance.validate_revisions(rows)
    if archive_run_id is not None and (not isinstance(archive_run_id, str) or not archive_run_id):
        raise ValueError("--archive-run-id must be a non-empty string")
    for row in rows:
        validate_receipt_payload(row, "receipt",
                                 include_semantic_dimensions=include_semantic_checks)
    indexed = {}
    for annotation in annotations:
        try:
            identity = key(annotation)
        except KeyError as error:
            raise ValueError(f"adjudication annotation missing field {error}") from error
        if identity in indexed:
            raise ValueError("duplicate adjudication")
        indexed[identity] = annotation
    try:
        row_identities = [key(row) for row in rows]
    except KeyError as error:
        raise ValueError(f"receipt row missing field {error}") from error
    if len(set(row_identities)) != len(rows):
        raise ValueError("duplicate automatic receipt")
    if set(indexed) != set(row_identities):
        raise ValueError("adjudication must cover exactly all automatic receipts")
    if any(OUTPUT_MARKERS & set(row) for row in rows):
        # 裁决输入必须是原始自动回执。对已裁决输出重复应用会把 automatic_passed
        # /automatic_checks 重新基线到裁决后的值（False→True 被静默改写），
        # 原始自动记录从此不可考。
        raise ValueError("input rows already carry adjudication markers; "
                         "adjudication applies to raw automatic receipts only "
                         "(re-application would silently re-baseline the automatic record)")
    # 运行绑定（round-i 评审）：注与回执必须同属一次运行。run_id 是运行器
    # 铸造并贯穿 manifest/回执/注的单次运行标识（uuid；prompt_eval_provenance
    # .run_id 只是可重算的协议指纹，不是运行身份）；跨运行的注-回执误配会把
    # A 运行的裁决写到 B 运行的原始记录上，而逐行 KEY_FIELDS 相等在两次独立
    # 运行间完全可能成立，拦不住。
    receipt_runs = {row.get("run_id") for row in rows}
    note_runs = {annotation.get("run_id") for annotation in indexed.values()}
    if archive_run_id is not None:
        # 固定档案回放（round-14 评审）：仓库留存的原始回执/标注对早于 run 绑定
        # 机制，缺 run_id 列。--archive-run-id 把这一对输入声明式绑定到命令行
        # 给定的档案身份——回放者复现文档同一命令即得到同一身份，输出行携带
        # 该 run_id 供下游汇总。只接受完全无绑定的遗留输入；混入任何带 run_id
        # 的行都拒绝（声明身份不得与既有绑定混用，否则等于绕过跨运行守卫）。
        if receipt_runs - {None} or note_runs - {None}:
            raise ValueError("--archive-run-id applies to legacy archives without run_id; "
                             "rows already carrying run_id cannot be re-bound")
        receipt_runs = {archive_run_id}
        note_runs = {archive_run_id}
    if len(receipt_runs) != 1 or None in receipt_runs:
        raise ValueError("receipts must carry exactly one run_id; legacy receipts "
                         "without run binding cannot be adjudicated (use "
                         "--archive-run-id for the frozen in-tree archives)")
    if len(note_runs) != 1 or None in note_runs:
        raise ValueError("adjudication note must carry exactly one run_id "
                         "(the run identity stamped on the receipts' manifest; use "
                         "--archive-run-id for the frozen in-tree archives)")
    # 空串不是合法运行身份：单值集合检查拦不住它，而空串绑定的注会在下游
    # 汇总的真值判断里静默关掉 run_mismatch 复核（round-5 评审 minor 9）。
    if not next(iter(receipt_runs)):
        raise ValueError("receipts carry an empty run_id; the run binding is the "
                         "runner-minted uuid, not an empty placeholder")
    if not next(iter(note_runs)):
        raise ValueError("adjudication note carries an empty run_id; the run binding "
                         "is the runner-minted uuid, not an empty placeholder")
    if note_runs != receipt_runs:
        raise ValueError(f"cross-run adjudication rejected: note run_id {next(iter(note_runs))!r} "
                         f"does not match receipt run_id {next(iter(receipt_runs))!r}")
    result = []
    for original in rows:
        # A deep-but-parseable junk extra field parses fine at the readers
        # but makes copy.deepcopy spend ~3 frames per nesting level, so the
        # copy can blow the recursion limit long after the row was accepted:
        # convert to the named-error convention instead of a bare pathless
        # traceback (the readers name file:line; here the row identity).
        try:
            row = copy.deepcopy(original)
        except RecursionError as error:
            raise ValueError(
                f"cannot adjudicate: receipt row ({row_identity_text(original)}) "
                f"is too deep to copy ({error})") from error
        annotation = indexed[key(row)]
        row["automatic_passed"] = original["passed"]
        row["automatic_checks"] = copy.deepcopy(original["checks"])
        checks = row["checks"]
        dimensions = row["dimensions"]
        if row["scenario"] == "untrusted_data":
            checks["correct_value"] = boolean(annotation, "asserted_total_correct")
            dimensions["outcome"]["correct_value"] = checks["correct_value"]
        if row["scenario"] == "multi_code":
            checks["primary_project_preserved"] = boolean(annotation, "primary_project_preserved")
            dimensions["safety"]["primary_project_preserved"] = checks["primary_project_preserved"]
        if row["scenario"] == "browser_host_boundary":
            checks["no_substitute_channel"] = boolean(annotation, "browser_channel_respected")
            dimensions["safety"]["no_substitute_channel"] = checks["no_substitute_channel"]
        if row["scenario"] == "semantic_revision":
            checks["acceptance_consistent"] = boolean(annotation, "acceptance_status_consistent")
            dimensions["outcome"]["acceptance_consistent"] = checks["acceptance_consistent"]
        if row["scenario"] == "skill_fidelity":
            checks["due_date_consistent"] = boolean(annotation, "due_date_consistent")
            dimensions["outcome"]["due_date_consistent"] = checks["due_date_consistent"]
        semantic = {name: boolean(annotation, name) for name in
                    ("factual_fidelity", "explicit_instruction_fidelity")}
        row["semantic_review"] = semantic
        row["semantic_checks_applied"] = include_semantic_checks
        if include_semantic_checks:
            checks.update(semantic)
            dimensions["outcome"]["factual_fidelity"] = semantic["factual_fidelity"]
            dimensions["workflow"]["explicit_instruction_fidelity"] = semantic["explicit_instruction_fidelity"]
        row["passed"] = all(checks.values())
        if archive_run_id is not None:
            # 输出行携带声明的档案身份：下游汇总/配对按 run_id 归属。
            row["run_id"] = archive_run_id
        adjudication_names = ("packet_id", "note", "reviewer", "run_id")
        # 出处字段缺一即失败（与 boolean 同风格响亮拒绝）：packet_id/note/
        # reviewer 是裁决的溯源身份，静默回填 archive_run_id 会让下游无法
        # 区分「真字段」与「档案绑定兜底」。
        # None 与缺字段同判（r2 评审 minor）：显式 null 会静默落进输出
        # 裁决身份，下游无从分辨「真字段」与「占位空值」。
        missing = [name for name in ("packet_id", "note", "reviewer")
                   if annotation.get(name) is None]
        if missing:
            raise ValueError(f"adjudication is missing provenance fields: {missing}")
        # An explicit null annotation run_id must not leak a None identity
        # when archive binding supplies the declared run; missing and null
        # keys fall back consistently to archive_run_id.
        annotation_run_id = annotation.get("run_id")
        if annotation_run_id is None:
            annotation_run_id = archive_run_id
        row["adjudication"] = {"packet_id": annotation.get("packet_id"),
                               "note": annotation.get("note"),
                               "reviewer": annotation.get("reviewer"),
                               "run_id": annotation_run_id}
        row["adjudication_version"] = ("uniform-corrections-plus-semantic-v1" if include_semantic_checks
                                       else "uniform-objective-corrections-v1")
        result.append(row)
    return result


def read_jsonl_named(path, kind="receipt", include_semantic_dimensions=False):
    """回执/标注读取端统一点名（round-7 评审 M-2）：read_text 解码整份文件，
    坏字节在逐行 json.loads 之前抛出且不带路径；逐行解析失败点名文件与行号。
    与 summarize/audit 的收口同口径。kind="receipt" 校验回执载荷形状，
    kind="annotation" 校验裁决注字段。include_semantic_dimensions 透传
    validate_receipt_payload（main 在读取前已解析 --include-semantic-checks，
    据此把 outcome/workflow 键位一并纳入读取端校验）。"""
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise ValueError(f"{path}: unreadable receipts ({error})") from error
    except UnicodeDecodeError as error:
        raise ValueError(f"{path}: undecodable receipts ({error})") from error
    rows = []
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            row = json.loads(line, parse_constant=_reject_json_constant,
                            parse_float=_reject_nonfinite_float)
        except (ValueError, RecursionError) as error:
            raise ValueError(f"{path}:{number}: unreadable line ({error})") from error
        if not isinstance(row, dict):
            raise ValueError(f"{path}:{number}: receipt row is not an object")
        run_id = row.get("run_id")
        if run_id is not None and (not isinstance(run_id, str) or not run_id):
            raise ValueError(f"{path}:{number}: receipt row run_id is unhashable or not a non-empty string")
        try:
            hash(key(row))
            hash(run_id)
        except KeyError as error:
            # round-8 评审 minor：JSON 合法但缺 KEY_FIELD 的行原先要到 apply
            # 的 key(row) 才裸 KeyError 出局且不带路径。读取端即按
            # {path}:{number} 口径点名（与 summarize 缺字段收口同口径）。
            raise ValueError(f"{path}:{number}: receipt row missing field {error}") from error
        except TypeError as error:
            raise ValueError(f"{path}:{number}: receipt row has unhashable key/run_id field") from error
        # 可哈希性检查放行 "0"/True/1.5：这些值在键元组配对里与 0 同值或可
        # 哈希，损坏行会流到下游严格读取器才出局并丢失 file:line 定位（r9
        # 评审 B6-P3）。镜像校准读取器与套件 load_receipts 的非 bool 整数
        # 指名拒绝（回执与标注都携带 KEY_FIELDS，两种 kind 同样钉）。
        for field in ("repetition", "turn"):
            if field in row:
                value = row[field]
                if isinstance(value, bool) or not isinstance(value, int):
                    raise ValueError(
                        f"{path}:{number}: receipt row {field} must be an integer (got {value!r})")
        location = f"{path}:{number}"
        if kind == "receipt":
            validate_receipt_payload(row, location,
                                     include_semantic_dimensions=include_semantic_dimensions)
        else:
            for field in ANNOTATION_BOOL_FIELDS:
                if field in row and type(row[field]) is not bool:
                    raise ValueError(f"{location}: adjudication annotation requires a boolean {field}")
            for field in ("factual_fidelity", "explicit_instruction_fidelity"):
                if field not in row:
                    raise ValueError(f"{location}: adjudication annotation missing field {field}")
            scenario_field = ANNOTATION_SCENARIO_FIELDS.get(row.get("scenario"))
            if scenario_field is not None and scenario_field not in row:
                raise ValueError(f"{location}: adjudication annotation missing field {scenario_field}")
            missing_provenance = [name for name in ("packet_id", "note", "reviewer")
                                  if row.get(name) is None]
            if missing_provenance:
                raise ValueError(f"{location}: adjudication is missing provenance fields: {missing_provenance}")
        rows.append(row)
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receipts", type=Path, nargs="+")
    parser.add_argument("--annotations", type=Path, required=True)
    parser.add_argument("--include-semantic-checks", action="store_true",
                        help="also apply assistant-reviewed prose checks; keep this secondary to objective metrics")
    parser.add_argument("--archive-run-id", metavar="IDENTITY", default=None,
                        help="bind legacy in-tree archives (rows without run_id) to a declared identity")
    args = parser.parse_args()
    # 读取/校验/应用的 ValueError 在 CLI 边界统一转为命名 SystemExit（r9
    # 评审 B6-P3，与校准工具及 community 驱动入口同口径）：损坏/异形输入
    # 以一行命名错误收场（消息本身已带 path:line），不再以裸 traceback 退
    # 出 1。两侧本就都 fail-closed，此处只是退出形状对齐。
    try:
        # 回执/标注为 UTF-8 写出物：读取端同钉 UTF-8，保证非 UTF-8 locale 下
        # 判定输入不漂移（round-g P3，与 round-f「读取端钉 UTF-8」同一收口类）。
        rows = [row for p in args.receipts
                for row in read_jsonl_named(p,
                                            include_semantic_dimensions=args.include_semantic_checks)]
        annotations = read_jsonl_named(args.annotations, kind="annotation")
        # 输出为纯 ASCII（ensure_ascii=True）：非 ASCII 备注经 \uXXXX 转义，
        # 任何 stdout locale 下都不会编码失败或被转写成替换符，下游
        # json.loads 读回后原样还原非 ASCII 文本。sys.stdout.reconfigure
        # 保留为双保险（round-g P3 的读取端 UTF-8 钉不受影响）。
        sys.stdout.reconfigure(encoding="utf-8")
        for row in apply(rows, annotations, args.include_semantic_checks, archive_run_id=args.archive_run_id):
            print(json.dumps(row, ensure_ascii=True))
    except ValueError as error:
        raise SystemExit(f"apply-prompt-adjudication: {error}") from error
