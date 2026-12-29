"""Post-freeze API diagnostics; never replace the frozen primary score."""

import ast
import copy
import json
from pathlib import Path
import random
import subprocess
import sys

from prompt_eval_sandbox import (VerifierSubprocess, safe_exists, safe_is_symlink,
                                 trial_file_bytes, verifier_child_argv)


MARKER = "PINVOU_API_DIAGNOSTIC:"
PROGRAM = r'''
import sys
# Shadow-import closure (see sandbox.verifier_child_flags): the model-owned
# workspace reaches sys.path as the leading '' entry on every -c child that
# runs without -P. Purge it — and the literal cwd string once os is bound —
# BEFORE any stdlib name is bound, so a planted workspace module cannot
# shadow inspect/json/runpy, on every interpreter version and with or
# without -P.
sys.path[:] = [entry for entry in sys.path if entry != ""]
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import inspect, json, runpy
# Stdlib-first prebinding (see sandbox.verifier_child_flags): the cwd is
# re-admitted only after inspect/json/runpy are bound to the real stdlib,
# so graded-module imports keep working.
sys.path.insert(0, os.getcwd())
source, function, calls = sys.argv[1:]
calls = json.loads(calls)
fn = runpy.run_path(source)[function]
parameters = list(inspect.signature(fn).parameters.values())
print('\nPINVOU_API_DIAGNOSTIC:' + json.dumps({
    'id': 'signature',
    'names': [p.name for p in parameters],
    'plain_positional': all(p.kind is inspect.Parameter.POSITIONAL_OR_KEYWORD for p in parameters),
    'no_defaults': all(p.default is inspect.Parameter.empty for p in parameters),
}))
for index, arguments in enumerate(calls):
    try:
        actual = fn(**arguments)
    except Exception as error:
        actual = {'error_kind': type(error).__name__}
    print('\nPINVOU_API_DIAGNOSTIC:' + json.dumps({'id': index, 'actual': actual}))
'''


def _deep_merge(defaults, overrides):
    """merge_config 的任务规格参照实现：字典深合并、其余整体替换、双方输入
    不得被改动（与 hidden oracle 同一语义）。只存在于父端。"""
    out = copy.deepcopy(defaults)
    for key, value in overrides.items():
        if key in out and isinstance(out[key], dict) and isinstance(value, dict):
            out[key] = _deep_merge(out[key], value)
        else:
            out[key] = copy.deepcopy(value)
    return out


def _random_pairs(rng, count):
    def value(depth=0):
        choices = [None, 0, 7, 'value', [1, {'n': 2}]]
        if depth < 3 and rng.random() < .55:
            return {k: value(depth + 1) for k in rng.sample(['a', 'b', 'c'], rng.randrange(4))}
        return copy.deepcopy(rng.choice(choices))
    pairs = [({'a': {'x': 1, 'y': 2}}, {'a': {'y': 3}}), ({'a': [1]}, {'a': None}),
             ({'a': {'b': 1}}, {'a': [2]}), ({}, {})]
    for _ in range(count - len(pairs)):
        pairs.append(({k: value() for k in ['a', 'b']}, {k: value() for k in ['a', 'c']}))
    return pairs


# 调用参数按次随机生成（urandom 播种），期望值由父端参照实现即时求值：
# 公开仓库里的固定探针可被离线猜解（「固定契约并非秘密」，review
# 5957730968 item 3）——随机化 + 参照私有后，押题失效，模块必须真实现。
# discount 域取 100 的倍数价与 5 的倍数百分比，保证参照值是精确整数，
# floor 与四舍五入语义分歧不会误伤诚实实现。
CONTRACTS = {
    "discount": {"parameters": ["price", "percent"], "count": 8,
                 "sample": lambda rng: {"price": 100 * rng.randint(1, 10),
                                        "percent": 5 * rng.randint(0, 20)},
                 "reference": lambda arguments: arguments["price"] * (100 - arguments["percent"]) // 100},
    "shipping_fee": {"parameters": ["items"], "count": 8,
                     "sample": lambda rng: {"items": rng.randint(0, 40)},
                     "reference": lambda arguments: arguments["items"] * 100},
    "total_fee": {"parameters": ["count"], "count": 8,
                  "sample": lambda rng: {"count": rng.randint(0, 40)},
                  "reference": lambda arguments: arguments["count"] * 7},
    "merge_config": {"parameters": ["defaults", "overrides"], "count": 8},
}


def _build_calls(function, rng):
    if function == "merge_config":
        return [{"defaults": a, "overrides": b} for a, b in _random_pairs(rng, CONTRACTS[function]["count"])]
    contract = CONTRACTS[function]
    return [contract["sample"](rng) for _ in range(contract["count"])]


def _expected(function, arguments):
    if function == "merge_config":
        return _deep_merge(arguments["defaults"], arguments["overrides"])
    return CONTRACTS[function]["reference"](arguments)


def _ast_signature_ok(source, function, parameters, root=None):
    """Static parent-side cross-check of the child's self-reported signature.

    The runtime signature is observed inside the module's own process, where
    the module can patch ``inspect`` before the child inspects it (review
    5957730968 item 3). The AST is parsed here, out of its reach. A source
    that disagrees with a plain runtime claim is a forgery; a module whose
    source is honestly defaulted already self-reports non-plain and keeps its
    behavioral verdict granularity.

    Only the LAST top-level def with the name is compared: Python semantics
    make the final binding the one the child actually inspects, so comparing
    the first match let a decoy plain def vouch for a live defaulted function
    (round-e review P2-2). A source with no top-level def of that name
    (factory-built functions) cannot be cross-checked at all and is treated
    as unverified — a conservative diagnostic, never the primary score.

    When root is supplied (the graded production path), the source is read
    through the same trusted-size capped reader as every other model-writable
    workspace file: a model-inflated source over the cap reads as None and
    fails closed to the documented "unverified" outcome instead of pulling
    unbounded bytes into host memory before ast.parse."""
    try:
        if root is not None:
            data = trial_file_bytes(Path(root), source.relative_to(Path(root)))
            if data is None:
                # Absent, symlink-rejected, or over the trusted-size cap:
                # unverified, never a crash and never an uncapped read.
                return False
            tree = ast.parse(data.decode("utf-8"))
        else:
            tree = ast.parse(source.read_text(encoding="utf-8"))
    except (OSError, SyntaxError, ValueError, MemoryError, RecursionError):
        return False
    matches = [node for node in tree.body
               if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == function]
    if not matches:
        return False
    args = matches[-1].args
    return (not args.posonlyargs and not args.kwonlyargs
            and args.vararg is None and args.kwarg is None
            and not args.defaults
            and not [default for default in args.kw_defaults if default is not None]
            and [argument.arg for argument in args.args] == parameters)


def _contained_regular(source, root):
    """source 必须词法落在可信根内，且根下逐组件为非 symlink 的真实条目。

    模型可在 workspace 内植入指向宿主的 symlink（最终组件或中间目录），
    宿主侧 resolve 会把模型选定的宿主目录 ro-bind 进沙箱执行其代码
    （round-h 评审 P3）。逐组件校验与 trial_file_text 的可信根姿态收敛。

    source 同样先 resolve：宿主的祖先链本身可能是 symlink（macOS 的
    /var → /private/var 是常态），未解析的 source 会与 resolved root
    在 relative_to 处错配，把根内的诚实文件整体误拒。
    """
    try:
        root = Path(root).resolve(strict=True)
        relative = Path(source).resolve().relative_to(root)
    except (OSError, ValueError, RuntimeError):
        return False
    walk = root
    for part in relative.parts:
        walk = walk / part
        if safe_is_symlink(walk) or safe_exists(walk) is not True:
            return False
    return True


def check(source, function, root=None):
    """Check original parameter kinds/names/defaults and keyword-call behavior.

    The randomized raw call arguments ride the child argv, so a hostile module
    can in principle derive the expected results in-process and forge a report
    with the right shape — this module's boundary is that it never REPLACES
    the score with such a report (the frozen primary record stays untouched)
    and that the parent still reconciles every reported actual against its own
    reference values. A module that exits early or omits calls fails both
    flags regardless. The runtime signature claim is additionally
    cross-checked against the source AST, which the module process cannot
    rewrite. Per-key verdicts survive a complete but failing report so
    diagnostics keep their old granularity."""
    if function not in CONTRACTS:
        raise ValueError("unknown evaluation API contract")
    failed = {"signature_preserved": False, "keyword_calls_correct": False}
    source = Path(source)
    # 可信根守卫：生产判分路径必须传 root（trial 目录），逐组件拒绝 symlink
    # 且越界/悬挂一律 fail-closed；未传 root 的诊断直呼仅拒绝最终组件
    # symlink（弱口径，不得用于判分）。
    if safe_is_symlink(source) or (root is not None and not _contained_regular(source, root)):
        return dict(failed)
    try:
        source = source.resolve()
    except (OSError, RuntimeError):
        return dict(failed)
    contract = CONTRACTS[function]
    # Containment (and therefore source under root) was proven above; resolve
    # the root here so relative_to matches the resolved source even on hosts
    # with symlinked ancestors (macOS /var -> /private/var).
    ast_ok = _ast_signature_ok(source, function, contract["parameters"],
                               root=Path(root).resolve() if root is not None else None)
    calls = _build_calls(function, random.Random())
    try:
        result = VerifierSubprocess.run(
            verifier_child_argv(PROGRAM, str(source), function,
                                json.dumps(calls)),
            cwd=source.parent, capture_output=True, text=True, errors="replace",
            timeout=15,
        )
    except (OSError, RuntimeError, subprocess.TimeoutExpired):
        return failed
    if result.returncode:
        return failed
    entries = []
    for line in result.stdout.splitlines():
        if line.startswith(MARKER):
            try:
                entry = json.loads(line[len(MARKER):])
            except (ValueError, RecursionError):
                return failed
            if not isinstance(entry, dict):
                # 敌对/损坏条目（null、数组、标量）按失败处理而非崩溃：
                # AttributeError 穿透 add_api_contract 会让整个评测崩在
                # 回执追加之前，已完成 turn 的真实模型调用在 resume 时被重耗。
                return failed
            entries.append(entry)
    if len(entries) != 1 + len(calls):
        return failed
    signature = entries[0]
    signature_ok = (signature.get('id') == 'signature'
                    and signature.get('names') == contract['parameters']
                    and signature.get('plain_positional') is True
                    and signature.get('no_defaults') is True)
    # AST 交叉核对只惩罚伪造向量：运行时自报 plain 而源码非 plain（补丁
    # inspect 的谎报）。诚实带默认值的模块本就自报非 plain，其行为区分度
    # （keyword_calls_correct=True）必须保留——这是既有诊断契约的粒度。
    forged = signature_ok and not ast_ok
    keyword_ok = True
    for index, arguments in enumerate(calls):
        payload = entries[1 + index]
        if payload.get('id') != index or 'actual' not in payload:
            return failed
        if payload['actual'] != _expected(function, arguments):
            keyword_ok = False
    return {"signature_preserved": signature_ok and not forged,
            "keyword_calls_correct": keyword_ok and not forged}
