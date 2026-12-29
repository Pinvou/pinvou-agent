"""Source identity and receipt compatibility for current evaluation tools."""

import hashlib
import json
from pathlib import Path
from types import ModuleType


def case_source_files(module):
    """Follow case generations and lateral prompt_eval_* grader imports."""
    pending, seen, paths = [module], set(), set()
    while pending:
        current = pending.pop()
        if id(current) in seen:
            continue
        seen.add(id(current))
        # Namespace/namespace-package modules have no __file__: skip their
        # own hash entry (same falsy-skip convention as the child filter
        # below) instead of a raw AttributeError.
        current_file = getattr(current, "__file__", None)
        if current_file:
            paths.add(Path(current_file).resolve())
        pending.extend(value for value in vars(current).values()
                       if isinstance(value, ModuleType)
                       and Path(getattr(value, "__file__", "") or "").stem.startswith("prompt_eval_"))
    return sorted(paths)


def source_identity(paths):
    sources = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
               for path in sorted(set(paths))}
    revision = hashlib.sha256(json.dumps(sources, sort_keys=True).encode()).hexdigest()
    return sources, revision


def run_id(manifest):
    """协议指纹：manifest 内容（排除 run_id 位）的哈希前 16 位。

    这不是运行标识——运行标识由运行器铸造（uuid，eval-prompt-suite.py /
    eval-prompt-community.py 落盘前写入 manifest，贯穿每条回执），resume
    复用既有 run_id。本函数保留为可重算的协议指纹（测试用它断言 run_id
    位被排除）；把它的返回值当运行身份会造成跨运行的裁决/配对误配
    （r2 评审 minor：旧 docstring 仍描述已被取代的内容哈希机制）。"""
    payload = {name: value for name, value in manifest.items() if name != "run_id"}
    return hashlib.sha256(json.dumps(payload, sort_keys=True, ensure_ascii=False)
                          .encode("utf-8")).hexdigest()[:16]


def model_profile_hash(identity):
    """模型 profile 冻结指纹：只吃代理从活设置解析出的稳定身份字段。

    输入是 ModelProxy.model_identity——路由口径字段（id/model/preset/
    上游 base_url/endpoint_mode/凭据引用），不含任何凭据值或每进程能力
    令牌，因此同配置跨进程同值（resume 因此可行），而 base_url/凭据引用
    漂移会改变指纹（resume 拒绝混行）。"""
    return hashlib.sha256(json.dumps(identity, sort_keys=True, ensure_ascii=False)
                          .encode("utf-8")).hexdigest()


def validate_revisions(rows, expected=None):
    """Allow wholly legacy corpora; never mix versions or resume stale rows."""
    values = [row.get("grader_revision") for row in rows]
    if any(value is not None and (not isinstance(value, str) or not value.strip())
           for value in values):
        raise ValueError("invalid grader_revision")
    revisions = set(values)
    if len(revisions) > 1:
        raise ValueError("mixed grader_revision receipts")
    if rows and expected is not None and revisions != {expected}:
        raise ValueError("resume requires the same grader_revision on every receipt")
    return next(iter(revisions), None)
