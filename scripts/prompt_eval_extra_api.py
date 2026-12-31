"""Post-freeze API diagnostics; never replace the frozen primary score."""

import ast
import copy
import json
import locale
import os
from pathlib import Path
import random
import secrets
import subprocess
import sys
import threading
from types import SimpleNamespace

from prompt_eval_sandbox import (VerifierSubprocess, safe_exists, safe_is_symlink,
                                 trial_file_bytes, verifier_child_argv)


MARKER = "PINVOU_API_DIAGNOSTIC:"
# Round-r9 P2-4 (B5 probe5: ~14.4 GiB of parent RSS from two seconds of
# module output): subprocess.run(capture_output=True) buffered the graded
# child's entire stdout/stderr in parent memory with no ceiling, so hostile
# or merely bugged model code could OOM the controller before the timeout
# kills the child — a crash before a receipt append re-spends real model
# calls on resume. The capture is now drained by reader threads and
# hard-capped at this many bytes PER STREAM, mirroring the trusted-size
# posture of MAX_TRIAL_FILE_BYTES for model-writable files; on exceed the
# reader drops its pipe end so the flooding child dies on its next write,
# and check() fails the diagnostic closed with the named reason below.
MAX_CHILD_CAPTURE_BYTES = 8 * 1024 * 1024
_CHILD_CAPTURE_EXCEEDED = "child_output_exceeded_capture_cap"
PROGRAM = r'''
import sys
# Shadow-import hygiene (see sandbox.verifier_child_flags): the model-owned
# workspace reaches sys.path as the leading '' entry on every -c child that
# runs without -P. Purge it — and the literal cwd string once os is bound —
# BEFORE any stdlib name is bound, so a planted workspace module cannot
# shadow inspect/json/runpy through that ''/cwd channel. That closes one
# shadowing channel, not every conceivable channel; the stream-integrity
# guarantee is carried by the emission prebind below, and the tool's trust
# level is disclosed in check().
sys.path[:] = [entry for entry in sys.path if entry != ""]
sys.pycache_prefix = None
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import inspect, json, runpy
# Stdlib-first prebinding (see sandbox.verifier_child_flags): the cwd is
# re-admitted only after inspect/json/runpy are bound to the real stdlib,
# so graded-module imports keep working.
sys.path.insert(0, os.getcwd())
# Emission prebind (same pattern as the sandbox unittest/oracle children):
# bind the marker names BEFORE the salt line is consumed and before the
# graded module runs. Every judgement-bearing marker is emitted through
# these local names (_stdout.write, never late-bound print/json.dumps), so
# a graded module's import-time hook on the shared stdlib json/builtins
# objects can neither capture the salt from this child's own signature
# emission nor swallow its report lines.
_dumps = json.dumps
_loads = json.loads
_stdout = sys.stdout
# Per-call capability secret: consumed from stdin BEFORE the module executes
# and bound into every marker line (same protocol as
# sandbox.run_unittest_bounded). The prebind above closes the
# capture/emission channel that an import-time hook used to reach through
# the child's own late-bound emissions; the documented residual is the
# __main__-introspection class (see check()): code running in this
# interpreter can still read sys.modules['__main__']._salt or walk frames.
_salt = _loads(sys.stdin.readline())['salt']
source, function, calls = sys.argv[1:]
calls = _loads(calls)
fn = runpy.run_path(source)[function]
parameters = list(inspect.signature(fn).parameters.values())
_stdout.write('\nPINVOU_API_DIAGNOSTIC:' + _dumps({
    'salt': _salt,
    'id': 'signature',
    'names': [p.name for p in parameters],
    'plain_positional': all(p.kind is inspect.Parameter.POSITIONAL_OR_KEYWORD for p in parameters),
    'no_defaults': all(p.default is inspect.Parameter.empty for p in parameters),
}) + '\n')
for index, arguments in enumerate(calls):
    try:
        actual = fn(**arguments)
    except Exception as error:
        actual = {'error_kind': type(error).__name__}
    _stdout.write('\nPINVOU_API_DIAGNOSTIC:' + _dumps(
        {'salt': _salt, 'id': index, 'actual': actual}) + '\n')
_stdout.flush()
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
# 5957730968 item 3）。随机化 + 每次运行经 stdin 首行下发的能力密钥
# （子程序在执行被测模块之前读取，并绑定进每条判定行；父端拒绝密钥不
# 符的条目）挡住了零成本的 import 期伪造；残差收敛为已披露的同解释器
# __main__ 帧内省类（模块运行期仍能看到自己的 argv 与运行帧）——盐值
# 协议与 AST 绑定核对的目标是把伪造门槛从平凡抬升到残差级，而非根除。
# discount 域取 100 的倍数价与 5 的倍数百分比，保证参照值是精确整数：
# 数值契约（discount/shipping_fee/total_fee）回报的 actual 必须是普通
# int——bool/float 一律判负（round-r9 P3-1，与条目 id 同一谓词）——以
# // 或 round 返回整数的诚实实现不受误伤，真除 / 返回浮点的实现不再
# 通过核对。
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

    Round-r2 P2-4 binding check: beyond the plain-signature comparison, the
    check rejects module-level REBINDING of the graded name after its final
    def in the AST-visible binding forms: ast.Name Store/Delete targets
    (plain/annotated/augmented assignment, with-as, for, and walrus
    targets), import-as aliases, def/class statements of the name, and
    except-as handlers — at any statement depth inside a scanned tail
    statement, so a class attribute or a nested def of the name is still
    caught. Round-r7 P2-3 adds the match-statement capture forms, whose
    capture names are plain strings instead of ast.Name nodes:
    `case <name>:` captures (ast.MatchAs.name), star captures
    (ast.MatchStar.name), and mapping-rest captures (ast.MatchMapping.rest)
    all rebind at module exec and are now binding-visible too; the `case _`
    wildcard carries no capture name (None) and stays accepted. That
    coverage is not exhaustive: constant-keyed runtime rebinding that
    produces no AST binding node (globals()["<name>"] = decoy) and a
    decorator on the graded def itself are NOT AST-visible to this
    diagnostic. In an HONEST marker stream both are still caught by
    the behavioral output gate (keyword_calls_correct), which fails the
    forged runtime on the reference calls — the honesty of the stream
    itself is the child program's emission-prebind guarantee, not
    something this AST check provides; this check is diagnostic-only and
    never promotes a source past that gate. The tail scan additionally
    rejects IMPORT-TIME-EXECUTABLE mentions: a module-level statement
    after the final def that uses/calls the graded name is exactly the
    stub-def import-time forgery shape — except for an inert
    `if __name__ == "__main__":` guard, whose body is unreached at import
    and in the verifier child (runpy.run_path runs the module under
    '<run_path>') unless the module rebinds `__name__` first (the
    disclosed same-interpreter residual class, where forged entries still
    need the __main__ frame to recover the stdin salt). Names
    merely referenced inside helper def/class bodies defined after the
    graded def are honest: their loads cannot rebind the vouched binding
    and call only the def this check just inspected (round-r6 P2-2 — the
    previous final-mention rule false-failed helper/class layouts, feeding
    passed=False into graded receipts).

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

    def _binds_name(node):
        # Any binding of the graded name at any depth of the statement tree.
        for sub in ast.walk(node):
            if isinstance(sub, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) \
                    and sub.name == function:
                return True
            if isinstance(sub, ast.Name) and sub.id == function \
                    and isinstance(sub.ctx, (ast.Store, ast.Delete)):
                return True
            if isinstance(sub, ast.alias):
                bound = sub.asname or sub.name.split(".")[0]
                if bound == function:
                    return True
            if isinstance(sub, ast.ExceptHandler) and sub.name == function:
                return True
            # Match capture forms carry the captured name as a plain string,
            # not an ast.Name node (round-r7 P2-3): `case <name>:` (MatchAs;
            # the `case _` wildcard has name None and never binds the graded
            # name), `case [..., *<name>]` (MatchStar), and
            # `case {..., **<name>}` (MatchMapping.rest). Executed proof:
            # `match _decoy: / case discount:` rebinds the graded name at
            # module exec exactly like an assignment would.
            if isinstance(sub, (ast.MatchAs, ast.MatchStar)) \
                    and sub.name == function:
                return True
            if isinstance(sub, ast.MatchMapping) and sub.rest == function:
                return True
        return False

    def _mentions_name(node):
        # Mirrors _binds_name's node coverage (mention for the tail scan is
        # the superset: any load, alias, def/class name, or match capture of
        # the graded name). The match arms are subsumed by the binding scan
        # in the current tail-scan order — a capture of the graded name is
        # itself a binding, and the binding check runs first — but the
        # mention walk stays semantically complete so a `case discount:`
        # arm is never invisible to future consumers of this helper
        # (round-r7 P2-3).
        for sub in ast.walk(node):
            if isinstance(sub, ast.Name) and sub.id == function:
                return True
            if isinstance(sub, ast.alias):
                bound = sub.asname or sub.name.split(".")[0]
                if bound == function:
                    return True
            if isinstance(sub, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) \
                    and sub.name == function:
                return True
            if isinstance(sub, (ast.MatchAs, ast.MatchStar)) \
                    and sub.name == function:
                return True
            if isinstance(sub, ast.MatchMapping) and sub.rest == function:
                return True
        return False

    def _inert_main_guard(node):
        # Exactly `if __name__ == "__main__": <body>` with no else clause.
        # The body is unreached at import and in the verifier child
        # (runpy.run_path uses '<run_path>') UNLESS the module rebinds
        # `__name__` first — a rebinding module is the disclosed
        # same-interpreter residual class, and even then its forged entries
        # still need the __main__ frame to recover the stdin salt. Anything
        # else (an inequality test, a non-"__main__" constant, or a
        # non-empty else that DOES run in the child) is not exempt.
        if not isinstance(node, ast.If) or node.orelse or not isinstance(node.test, ast.Compare):
            return False
        compare = node.test
        if len(compare.ops) != 1 or not isinstance(compare.ops[0], ast.Eq):
            return False
        left, right = compare.left, compare.comparators[0]
        return any(isinstance(side, ast.Name) and side.id == "__name__"
                   and isinstance(other, ast.Constant) and other.value == "__main__"
                   for side, other in ((left, right), (right, left)))

    matches = [(index, node) for index, node in enumerate(tree.body)
               if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == function]
    if not matches:
        return False
    last_def_index, last_def = matches[-1]
    args = last_def.args
    if not (not args.posonlyargs and not args.kwonlyargs
            and args.vararg is None and args.kwarg is None
            and not args.defaults
            and not [default for default in args.kw_defaults if default is not None]
            and [argument.arg for argument in args.args] == parameters):
        return False
    # Binding/mention scan: statements at or before the final def are the
    # graded definition chain itself (Python semantics give the final def
    # the binding), so only the tail after it can smuggle a forgery past a
    # plain-looking def.
    for index, statement in enumerate(tree.body):
        if index <= last_def_index:
            continue
        if _binds_name(statement):
            # Module-level rebinding after the graded def: the runtime
            # signature the child reports no longer belongs to the plain def
            # this check just vouched for.
            return False
        if isinstance(statement, (ast.FunctionDef, ast.AsyncFunctionDef,
                                  ast.ClassDef)):
            # Helper def/class layouts: loads merely nested in their bodies
            # cannot rebind the vouched binding and only call the graded def
            # itself, so they are honest mentions (round-r6 P2-2); any
            # rebinding inside them was caught by the scan above.
            continue
        if _mentions_name(statement) and not _inert_main_guard(statement):
            # Import-time-executable tail statement mentioning the graded
            # name: an unguarded module-level use/call of the name after
            # the def is exactly the stub-def import-time forgery shape.
            return False
    return True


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


def _run_bounded(argv, *, cwd, input_text, timeout):
    """VerifierSubprocess.run with a hard per-stream capture cap.

    capture_output=True buffers the graded child's entire stdout/stderr in
    parent memory, and the child executes model-owned code for up to
    ``timeout`` seconds — B5 measured ~14.4 GiB of parent RSS from two
    seconds of module output, enough to OOM the controller before the
    timeout can kill the child (round-r9 P2-4). Instead of an unbounded
    buffer, the child's streams are real pipes drained by reader threads
    that keep at most MAX_CHILD_CAPTURE_BYTES per stream; on exceed a
    reader closes its end so the flooding child fails on its next write
    (EPIPE / BrokenPipeError) and run() returns well inside the timeout
    instead of buffering GiBs.

    Everything else keeps the previous semantics: the sandboxed routing and
    environment of VerifierSubprocess.run, the wall-clock ``timeout``
    (TimeoutExpired still raises), the returncode, and every spawn fault
    (OSError, RuntimeError, subprocess.SubprocessError) propagates
    unchanged. In production run() leaves ``result.stdout`` empty because
    the streams are parent-held pipe fds rather than PIPE; fault-injection
    test doubles that do return a captured stdout keep theirs. The drained
    bytes decode with the same preferred-encoding/replace pairing that
    ``text=True, errors="replace"`` used before the cap existed.

    Returns a namespace with ``returncode``, ``stdout``, ``stderr``,
    ``capture_exceeded`` and ``capture_reason`` (the named
    _CHILD_CAPTURE_EXCEEDED reason when the cap tripped, else None)."""
    stdout_read, stdout_write = os.pipe()
    try:
        stderr_read, stderr_write = os.pipe()
    except BaseException:
        # Round-r7 P3: if the second os.pipe() fails (EMFILE under fd
        # pressure), the first pair would leak — and check()'s OSError
        # catch means every repeated diagnostic attempt accumulates one
        # more leaked pair. Close both ends of the first pair and re-raise
        # the spawn fault unchanged.
        for fd in (stdout_read, stdout_write):
            try:
                os.close(fd)
            except OSError:
                pass
        raise
    exceeded = threading.Event()
    captured = {}

    def _drain(read_fd, stream):
        chunks = bytearray()
        try:
            while True:
                chunk = os.read(read_fd, 65536)
                if not chunk:
                    break
                if len(chunks) + len(chunk) > MAX_CHILD_CAPTURE_BYTES:
                    # Fail closed: drop the read end so the flooding child
                    # dies on its next write instead of streaming unbounded
                    # bytes, and remember the named reason.
                    exceeded.set()
                    break
                chunks += chunk
        finally:
            os.close(read_fd)
        captured[stream] = bytes(chunks)

    threads = []
    writes_open = True
    try:
        for read_fd, stream in ((stdout_read, "stdout"), (stderr_read, "stderr")):
            try:
                thread = threading.Thread(target=_drain, args=(read_fd, stream),
                                          daemon=True)
                thread.start()
            except BaseException:
                os.close(read_fd)  # no started reader owns this end
                raise
            threads.append(thread)
        try:
            result = VerifierSubprocess.run(
                argv, cwd=cwd, input=input_text,
                stdout=stdout_write, stderr=stderr_write,
                text=True, errors="replace", timeout=timeout)
        finally:
            writes_open = False
            # Close the parent's copies of the write ends so the readers see
            # EOF even when run() raised (timeout kill / spawn fault).
            os.close(stdout_write)
            os.close(stderr_write)
            for thread in threads:
                thread.join(timeout=5)
    except BaseException:
        if writes_open:
            # A reader already started would otherwise wait forever on a
            # write end this failure path never closed.
            for write_fd in (stdout_write, stderr_write):
                try:
                    os.close(write_fd)
                except OSError:
                    pass
        raise
    encoding = locale.getpreferredencoding(False)
    stdout_text = captured.get("stdout", b"").decode(encoding, "replace")
    if getattr(result, "stdout", None) is not None:
        # A fault-injection test double returned its own captured stdout;
        # production leaves it None because the pipes above own the capture.
        stdout_text = result.stdout
    return SimpleNamespace(
        returncode=result.returncode, stdout=stdout_text,
        stderr=captured.get("stderr", b"").decode(encoding, "replace"),
        capture_exceeded=exceeded.is_set(),
        capture_reason=_CHILD_CAPTURE_EXCEEDED if exceeded.is_set() else None)


def check(source, function, root=None):
    """Check original parameter kinds/names/defaults and keyword-call behavior.

    Each diagnostic run carries a fresh capability secret on the child's
    stdin FIRST line; the child program reads it before the module executes
    and binds it into every marker line, and the parent rejects entries whose
    secret differs. The child also prebinds its emission names
    (json.dumps/json.loads/sys.stdout) before the secret is consumed, so a
    graded module cannot capture the secret from the child's own marker
    emission or silence its report lines. The randomized raw call arguments
    still ride the child argv and the reference is public, so a hostile
    module that introspects the running __main__ frame to recover the secret
    can still forge a report — that __main__-introspection class remains the
    dominant documented residual, not the only conceivable one; the salt
    protocol, the emission prebind, and the AST binding check in
    _ast_signature_ok raise the bar from trivial import-time forgery to that
    residual class, not to perfection. This module's boundary remains that
    it never REPLACES the score with such a report (the frozen primary
    record stays untouched) and that the parent still reconciles every
    reported actual against its own reference values, type-strictly for the
    numeric contracts (a plain non-bool int actual). A module that exits
    early or omits calls fails
    both flags regardless. The child's captured stdout/stderr are drained
    through capped pipes: output beyond MAX_CHILD_CAPTURE_BYTES per stream
    breaks the pipe, kills the flooding child, and fails the diagnostic
    closed (round-r9 P2-4). The runtime signature claim is additionally
    cross-checked against the source AST, which the module process cannot
    rewrite: post-def rebinding of the graded name, and import-time-
    executable post-def mentions of it (references merely nested in helper
    def/class bodies stay honest), both fail the check. Per-key
    verdicts survive a complete but failing report so diagnostics keep
    their old granularity."""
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
    salt = secrets.token_hex(16)
    try:
        result = _run_bounded(
            verifier_child_argv(PROGRAM, str(source), function,
                                json.dumps(calls)),
            cwd=source.parent, input_text=json.dumps({"salt": salt}) + "\n",
            timeout=15,
        )
    except (OSError, RuntimeError, subprocess.SubprocessError):
        # subprocess.SubprocessError covers TimeoutExpired and every other
        # spawn-fault subclass (aligned with sandbox._spawn_failed), so a
        # runner-level spawn fault fails the diagnostic closed instead of
        # escaping check() before a receipt is written.
        return failed
    if result.capture_exceeded:
        # Round-r9 P2-4: the child's output exceeded the per-stream capture
        # cap — the same harm class as the AST source read's
        # MAX_TRIAL_FILE_BYTES cap (untrusted volume must not be pulled into
        # host memory). The readers already broke the pipe so the flooding
        # child died fail-closed; the truncated stream is treated as
        # unverified instead of parsed.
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
            if entry.get('salt') != salt:
                # 盐值绑定核对：缺盐（预先写好的 import 期伪造读不到 stdin
                # 密钥——子程序在被测模块执行前已消费）或错盐的条目一律
                # 判负，而不是让伪造条目混进核对。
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
        entry_id = payload.get('id')
        if (not isinstance(entry_id, int) or isinstance(entry_id, bool)
                or entry_id != index or 'actual' not in payload):
            # JSON false == 0 in Python: the id must be a plain non-bool int
            # or a forged salt-valid call entry at index 0 slips through the
            # identity check (round-r4 review follow-up).
            return failed
        actual = payload['actual']
        if (function != "merge_config"
                and (not isinstance(actual, int) or isinstance(actual, bool))):
            # Round-r9 P3-1 (B5): the numeric contracts' reference values are
            # exact ints, so the reported actual must be a plain non-bool int
            # — JSON true == 1, 0 == False and 700 == 700.0 must not
            # reconcile (same predicate as the entry-id check above).
            # merge_config's expected values are deep-merged dicts, which no
            # bool/float can equal, so its comparison has no confusion
            # family. A type-wrong actual fails keyword_calls_correct like a
            # wrong value — the diagnostic's per-key granularity is kept for
            # complete but failing reports (including the child's honest
            # {'error_kind': ...} markers), and whole-report fail-closed
            # stays reserved for structural stream violations (salt gate,
            # entry shape, ids, counts).
            keyword_ok = False
        elif actual != _expected(function, arguments):
            keyword_ok = False
    return {"signature_preserved": signature_ok and not forged,
            "keyword_calls_correct": keyword_ok and not forged}
