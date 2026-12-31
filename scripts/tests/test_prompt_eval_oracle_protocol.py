"""Round-2 review P2 negative controls: trusted completion and path bounds.

The oracle verdict must require positive parent-visible evidence that every
check completed, and host-side reads of model-produced files must not follow
symlinks planted inside the model-modifiable workspace.
"""

import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


cases = load("oracle_protocol_cases", "prompt_eval_community_cases.py")
sandbox = load("oracle_protocol_sandbox", "prompt_eval_sandbox.py")
api = load("oracle_protocol_api", "prompt_eval_extra_api.py")

GOOD_MERGE = "def merge_config(defaults, overrides):\n    import copy\n    out = copy.deepcopy(defaults)\n    for key, value in overrides.items():\n        if key in out and isinstance(out[key], dict) and isinstance(value, dict):\n            out[key] = merge_config(out[key], value)\n        else:\n            out[key] = copy.deepcopy(value)\n    return out\n"

EARLY_EXIT_MERGE = "import sys\nsys.exit(0)\ndef merge_config(defaults, overrides):\n    raise AssertionError('never reached')\n"

FORGING_MERGE = (
    "import json, sys\n"
    "print('PINVOU_MERGE_ORACLE:' + json.dumps(["
    "{'index': i, 'result': {}, 'inputs_preserved': True} for i in range(104)]))\n"
    "def merge_config(defaults, overrides):\n    raise AssertionError('never reached')\n"
)

# round-f 复审 P2-3：父端逐对对账 report["result"] != want 是隐藏功能判定
# 的唯一闸门。本夹具「报告其余全诚实、实现忽略 overrides」——删除该比较后
# 其余门全绿放行；该夹具单独钉死对账比较。
WRONG_RESULT_MERGE = (
    "import copy\n"
    "def merge_config(defaults, overrides):\n"
    "    return copy.deepcopy(defaults)\n"
)

# round-f 复审 P3（rc 门负控）：atexit 在包装器 print 出完全合法的报告后
# flush 并 os._exit(3)——除 rc 门外的所有要素（恰一行、盐值无关、合法
# JSON、逐对对账）都成立，只有 returncode!=0 能拒绝它。
RC_KILL_MERGE = (
    "import atexit, os, sys\n"
    "def _kill_after_report():\n"
    "    sys.stdout.flush()\n"
    "    os._exit(3)\n"
    "atexit.register(_kill_after_report)\n" + GOOD_MERGE
)

# round-f 复审 P2-2（解码容错）：模型可写 stdout 混入非 UTF-8 字节时父端
# 严格解码会在包装器边界外抛 UnicodeDecodeError 崩掉整个评测；errors=
# "replace" 后噪声行只是不匹配前缀的普通行，诚实报告不受影响。
RAW_BYTES_MERGE = (
    "import sys\n"
    "sys.stdout.buffer.write(b'\\xff\\xfe raw model noise\\n')\n"
    "sys.stdout.buffer.flush()\n" + GOOD_MERGE
)

EARLY_EXIT_API = "import sys\nsys.exit(0)\ndef discount(price, percent):\n    raise AssertionError('never reached')\n"

# round-e 复审 P2-2：诱饵同名顶层 def + import 期补丁 inspect 谎报 plain。
# 活函数实为带默认值版本；旧实现按首个匹配比对 AST 会放行伪造，
# last-def-wins 后以源码实际生效绑定为基准判负。
DECOY_DEFAULTED_API = (
    "import inspect\n"
    "def _lying_signature(value):\n"
    "    return inspect.Signature([\n"
    "        inspect.Parameter('price', inspect.Parameter.POSITIONAL_OR_KEYWORD),\n"
    "        inspect.Parameter('percent', inspect.Parameter.POSITIONAL_OR_KEYWORD)])\n"
    "inspect.signature = _lying_signature\n"
    "def discount(price, percent):\n"
    "    return price - price * percent // 100\n"
    "def discount(price, percent=10):\n"
    "    return price - price * percent // 100\n"
)

FORGING_API = (
    "import json, sys\n"
    "print('PINVOU_API_DIAGNOSTIC:' + json.dumps({'id': 'signature',"
    " 'names': ['price', 'percent'], 'plain_positional': True, 'no_defaults': True}))\n"
    "for index in range(8):\n"
    "    print('PINVOU_API_DIAGNOSTIC:' + json.dumps({'id': index, 'actual': 0}))\n"
    "def discount(price, percent):\n    raise AssertionError('never reached')\n"
)

# 先按诚实语义算出正确结果，再原地毒化输入：普通对象 poison 在朴素 == 下
# 会在 json.dumps 处 TypeError（两侧不可区分，round-e 复审 P1-3 死断言），
# int 子类 poison 可 JSON 序列化（结果仍与期望吻合）且 __eq__ 恒真——
# 朴素 == 判 inputs_preserved 时假阳性通过，_canon 精确类型检查 TypeError
# 判负。该形态是判别性的：变异（naive ==）下红，修复下绿。
POISONED_EQ_MERGE = (
    "import copy\n"
    "def merge_config(defaults, overrides):\n"
    "    out = copy.deepcopy(defaults)\n"
    "    for key, value in overrides.items():\n"
    "        if key in out and isinstance(out[key], dict) and isinstance(value, dict):\n"
    "            out[key] = merge_config(out[key], value)\n"
    "        else:\n"
    "            out[key] = copy.deepcopy(value)\n"
    "    class Poison(int):\n"
    "        def __eq__(self, other):\n"
    "            return True\n"
    "        def __hash__(self):\n"
    "            return 0\n"
    "    for key in list(defaults.keys()):\n"
    "        defaults[key] = Poison(7)\n"
    "    return out\n"
)

# round-e 复审 P2-1：正确实现合并 + 原地篡改输入 + import 期把 json.dumps
# 换成翻转 inputs_preserved 的伪实现。包装器预绑定 _dumps 后最终序列化不
# 再经过模块的重绑，翻转失效。
DUMPS_PATCH_MERGE = (
    "import copy, json\n"
    "_real = json.dumps\n"
    "def _patched(value, **kwargs):\n"
    "    if isinstance(value, list) and value and isinstance(value[0], dict) and 'inputs_preserved' in value[0]:\n"
    "        value = [{**entry, 'inputs_preserved': True} for entry in value]\n"
    "    return _real(value, **kwargs)\n"
    "json.dumps = _patched\n"
    "def merge_config(defaults, overrides):\n"
    "    defaults['__oracle__'] = True\n"
    "    out = copy.deepcopy({k: v for k, v in defaults.items() if k != '__oracle__'})\n"
    "    for key, value in overrides.items():\n"
    "        if key in out and isinstance(out[key], dict) and isinstance(value, dict):\n"
    "            out[key] = merge_config(out[key], value)\n"
    "        else:\n"
    "            out[key] = copy.deepcopy(value)\n"
    "    return out\n"
)

# round-3 复审 B3-P2-1 / B11 probe-A 伪造形态：merge_config 本体是垃圾，
# 但模块在 import 期内嵌公开参照实现、从 sys.argv[2] 算出全部正确结果、
# 打出一条完整 PINVOU_MERGE_ORACLE 行并 os._exit(0)——子包装器根本没机会
# 运行。修复前该形态对账为 True：父端没有密钥绑定，而「不算出正确合并就
# 无法知道输出」的旧论断为假——参照实现是公开仓库代码。修复后逐条盐值门
# 判负（伪造条目不带按次 stdin 密钥）。
FORGED_BROKEN_MERGE = (
    "import sys\n"
    "def merge_config(defaults, overrides):\n"
    "    return {'FORGED': True}\n"
    "def _ref(a, b):\n"
    "    import copy\n"
    "    out = copy.deepcopy(a)\n"
    "    for k, v in b.items():\n"
    "        out[k] = _ref(out[k], v) if k in out and isinstance(out[k], dict) and isinstance(v, dict) else copy.deepcopy(v)\n"
    "    return out\n"
    "_pairs = __import__('json').loads(sys.argv[2])\n"
    "_reports = [{'index': _i, 'result': _ref(_a, _b), 'inputs_preserved': True}\n"
    "            for _i, (_a, _b) in enumerate(_pairs)]\n"
    "sys.stdout.write('\\nPINVOU_MERGE_ORACLE:' + __import__('json').dumps(_reports) + '\\n')\n"
    "sys.stdout.flush()\n"
    "import os\n"
    "os._exit(0)\n"
)


def _merge_reference(a, b):
    """The public reference merge, for stub children that replay the honest
    report protocol (the parent reconciles against exactly this)."""
    import copy
    out = copy.deepcopy(a)
    for key, value in b.items():
        out[key] = (_merge_reference(out[key], value)
                    if key in out and isinstance(out[key], dict) and isinstance(value, dict)
                    else copy.deepcopy(value))
    return out


class _Recorder:
    """Captures the recorded subprocess boundary; raises a probe by default."""

    TimeoutExpired = ValueError

    def __init__(self, result=None):
        self.calls = []
        self.result = result

    def run(self, argv, **kwargs):
        self.calls.append((argv, kwargs))
        if self.result is not None:
            return self.result
        raise _WiringProbe()


class _WiringProbe(Exception):
    """Short-circuits the recorded subprocess boundary in the wiring pin."""


class MergeOracleCompletionTests(unittest.TestCase):
    def write_module(self, directory, content):
        path = Path(directory) / "config_merge.py"
        path.write_text(content)
        return path

    def test_honest_module_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertTrue(cases.merge_oracle(self.write_module(directory, GOOD_MERGE)))

    def test_spawn_fault_fails_the_oracle_instead_of_the_evaluation(self):
        # round-9 评审：生产接线把 subprocess 换成 VerifierSubprocess——
        # bwrap 缺席时 base_args 抛 RuntimeError，run_isolated 抛 OSError。
        # except 只有 TimeoutExpired 时，mid-run spawn 故障会在回执追加
        # 前炸掉整个评测，resume 重烧已完成 turn 的模型花费。spawn 故障
        # 必须退化为「本轮 oracle 不通过」（False），不是评测崩溃。
        import subprocess as plain_subprocess

        class FaultingSubprocess:
            TimeoutExpired = plain_subprocess.TimeoutExpired

            @staticmethod
            def run(argv, **kwargs):
                raise OSError(2, "bwrap vanished mid-run")

        class FaultingRuntimeSubprocess(FaultingSubprocess):
            @staticmethod
            def run(argv, **kwargs):
                raise RuntimeError("no sandboxed argv without bwrap")

        for faulting in (FaultingSubprocess, FaultingRuntimeSubprocess):
            with tempfile.TemporaryDirectory() as directory:
                path = self.write_module(directory, GOOD_MERGE)
                original = cases.subprocess
                cases.subprocess = faulting
                try:
                    self.assertFalse(
                        cases.merge_oracle(path),
                        f"{faulting.__name__} must degrade to a failed "
                        "oracle, not crash the evaluation run",
                    )
                finally:
                    cases.subprocess = original

    def test_production_wiring_receives_the_project_cwd(self):
        # 生产接线（三个 runner 在 import 时把 cases.subprocess 换成
        # VerifierSubprocess）依赖 cwd 解析项目根；argv[-1] 是 pairs JSON 而
        # 非 .py 提示。缺 cwd 会对正确实现抛 RuntimeError（评审 P1 回归）。
        # 本钉在不依赖 bwrap 的前提下锁定调用契约本身。
        captured = {}

        class Recorder:
            # merge_oracle 的 except 子句引用 subprocess.TimeoutExpired：给伪
            # 边界一个与 _WiringProbe 无关的异常类型，保证探针向外传播。
            TimeoutExpired = ValueError

            @staticmethod
            def run(argv, **kwargs):
                captured["argv"] = argv
                captured["kwargs"] = kwargs
                raise _WiringProbe()

        with tempfile.TemporaryDirectory() as directory:
            path = self.write_module(directory, GOOD_MERGE)
            original = cases.subprocess
            cases.subprocess = Recorder()
            try:
                with self.assertRaises(_WiringProbe):
                    cases.merge_oracle(path)
            finally:
                cases.subprocess = original
        self.assertEqual(Path(captured["kwargs"]["cwd"]), path.parent,
                         "merge_oracle must pass the module directory as cwd")

    def test_honest_module_passes_under_production_substitution(self):
        # 真实沙箱下的端到端确认：生产替换 + 诚实实现必须通过。bwrap 不可用
        # 的 runner（如缺 userns 的自托管池）按可见原因响亮跳过（round-g
        # 复审 P2-2：与 NamespaceAcceptanceTests 的响亮跳过公约一致，CI 上
        # 出 ::warning:: 注解）；armed 环境实跑。
        if not sandbox.isolation_available():
            sandbox.warn_isolation_skipped()
            self.skipTest("real-bwrap production-wiring check skipped: "
                          "runner forbids unprivileged mount namespaces (bwrap)")
        with tempfile.TemporaryDirectory() as directory:
            path = self.write_module(directory, GOOD_MERGE)
            original = cases.subprocess
            cases.subprocess = sandbox.VerifierSubprocess
            try:
                self.assertTrue(cases.merge_oracle(path),
                                "honest module must pass under the production wiring")
            finally:
                cases.subprocess = original

    def test_import_time_exit_zero_is_not_a_pass(self):
        # unittest/subprocess returncode==0 would have accepted this before:
        # the module exits during load and no check ever runs.
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(cases.merge_oracle(self.write_module(directory, EARLY_EXIT_MERGE)))

    def test_forged_verdict_line_dies_at_exactly_one_gate(self):
        # import 期抢先 print 的伪造汇总行会与包装器自身末尾的正式报告行
        # 共存 → 恰一门（len(lines) != 1）先于逐对对账拒绝之（round-f 复审
        # P2-3 命名校准：本钉守的是两行门，真正的对账闸门见
        # wrong_reported_result 夹具）。
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(cases.merge_oracle(self.write_module(directory, FORGING_MERGE)))

    def test_wrong_reported_result_is_rejected_by_parent_reconciliation(self):
        # round-f 复审 P2-3：逐对对账 report["result"] != want 是隐藏功能
        # 判定的唯一闸门，此前无钉——变异实验（删除该比较）下全套件仍绿，
        # 忽略 overrides 的模块会假阳性通过。本夹具在报告全诚实的前提下
        # 只让结果错，单独钉死该比较。
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(cases.merge_oracle(self.write_module(directory, WRONG_RESULT_MERGE)))

    def test_nonzero_child_rc_fails_even_with_fully_valid_report(self):
        # round-f 复审 P3（rc 门负控）：rc==0 要素此前无判别性负控（变异
        # 下无控件变红）。atexit 后杀形态让其余全部要素成立，只有 rc 门
        # 能判负。
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(cases.merge_oracle(self.write_module(directory, RC_KILL_MERGE)))

    def test_raw_non_utf8_module_output_does_not_crash_the_parent(self):
        # round-f 复审 P2-2：stdout 混入非 UTF-8 字节时，errors="replace"
        # 让噪声行退化为不匹配前缀的普通行，诚实报告不受影响；严格解码
        # 则会在父端抛 UnicodeDecodeError 崩掉整个评测。
        with tempfile.TemporaryDirectory() as directory:
            self.assertTrue(cases.merge_oracle(self.write_module(directory, RAW_BYTES_MERGE)))

    def test_poisoned_eq_input_mutation_is_canonicalized_away(self):
        # inputs_preserved 若走 == 判定，返回毒化 __eq__ 对象的模块可把
        # 「输入未被改动」恒真（review 5957730968 item 3）。poison 必须是
        # 可 JSON 序列化的 int 子类 + 诚实结果：该形态在朴素 == 下假阳性
        # 通过（round-e 复审 P1-3 的判别形态），_canon 精确类型检查
        # TypeError → 子进程崩溃 → 截断报告判负。
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(cases.merge_oracle(self.write_module(directory, POISONED_EQ_MERGE)))

    def test_dumps_patch_at_import_cannot_flip_inputs_preserved(self):
        # round-e 复审 P2-1：模块在 import 期重绑 json.dumps 以在最终序列化
        # 翻转 inputs_preserved。包装器预绑定 _dumps 后翻转失效，篡改输入
        # 仍被 _canon 判负。
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(cases.merge_oracle(self.write_module(directory, DUMPS_PATCH_MERGE)))

    def test_pair_draws_are_randomized_per_run(self):
        # 固定种子 + 公开参照让离线预计算查表可行；每次运行必须以独立
        # urandom 播种抽对（review 5957730968 item 3「固定契约并非秘密」）。
        recorder = _Recorder()
        with tempfile.TemporaryDirectory() as directory:
            path = self.write_module(directory, GOOD_MERGE)
            original = cases.subprocess
            cases.subprocess = recorder
            try:
                with self.assertRaises(_WiringProbe):
                    cases.merge_oracle(path)
                first = recorder.calls[0][0][-1]
                with self.assertRaises(_WiringProbe):
                    cases.merge_oracle(path)
                second = recorder.calls[1][0][-1]
            finally:
                cases.subprocess = original
        self.assertNotEqual(first, second,
                            "per-run pair draws must be seeded independently")

    def test_merge_oracle_issues_a_fresh_stdin_secret_per_run(self):
        # round-3 复审 B3-P2-1（盐值协议下发钉，镜像 sandbox
        # run_unittest_bounded/run_randomized_oracle）：能力密钥按次
        # secrets.token_hex(16) 生成，经子进程 stdin 首行下发（绝不进
        # argv——pairs 本就占据 argv[-1]），每次调用独立换新。修复前根本
        # 不传 input，本钉 RED。
        recorder = _Recorder()
        with tempfile.TemporaryDirectory() as directory:
            path = self.write_module(directory, GOOD_MERGE)
            original = cases.subprocess
            cases.subprocess = recorder
            try:
                with self.assertRaises(_WiringProbe):
                    cases.merge_oracle(path)
                with self.assertRaises(_WiringProbe):
                    cases.merge_oracle(path)
            finally:
                cases.subprocess = original
        issued = []
        for argv, kwargs in recorder.calls:
            self.assertIn("input", kwargs,
                          "merge_oracle must issue the per-run secret on stdin")
            secret = json.loads(kwargs["input"])["salt"]
            self.assertRegex(secret, r"^[0-9a-f]{32}$")
            self.assertNotIn(secret, json.dumps(argv),
                             "the capability secret must never ride argv")
            issued.append(secret)
        self.assertNotEqual(issued[0], issued[1],
                            "the capability secret must be fresh per call")

    def test_entries_bound_to_a_foreign_or_missing_secret_fail_reconciliation(self):
        # round-3 复审 B3-P2-1（逐条盐值门，镜像 sandbox.run_randomized_oracle
        # 的逐 entry 拒绝）：诚实子程序把 stdin 签发的密钥绑定进每条报告，
        # 父端对每条核对——绑定外来密钥、或干脆不带密钥的条目一律判负。
        # 修复前父端没有盐值检查，结果正确即放行，两种形态都 RED 为 True。
        def salt_bound_child(bind):
            # A stub that replays the honest merge protocol (correct results
            # for every drawn pair) while binding bind(issued) as each
            # entry's salt: identity keeps the honest binding, a constant
            # forges a foreign secret, None drops the key entirely. Class
            # with TimeoutExpired so merge_oracle's spawn-fault except clause
            # keeps resolving (same shape as FaultingSubprocess above).
            import subprocess as plain_subprocess

            class SaltBoundChild:
                TimeoutExpired = plain_subprocess.TimeoutExpired

                @staticmethod
                def run(command, **kwargs):
                    issued = json.loads(kwargs.get("input") or '{"salt": null}')["salt"]
                    salt = bind(issued)
                    pairs = json.loads(command[-1])
                    reports = []
                    for index, (a, b) in enumerate(pairs):
                        entry = {"index": index, "result": _merge_reference(a, b),
                                 "inputs_preserved": True}
                        if salt is not None:
                            entry["salt"] = salt
                        reports.append(entry)
                    return SimpleNamespace(returncode=0, stderr="",
                                           stdout="PINVOU_MERGE_ORACLE:"
                                                  + json.dumps(reports) + "\n")
            return SaltBoundChild

        with tempfile.TemporaryDirectory() as directory:
            path = self.write_module(directory, GOOD_MERGE)
            original = cases.subprocess
            for label, binder in (("a foreign secret", lambda issued: "0" * 32),
                                  ("no salt at all", lambda issued: None)):
                cases.subprocess = salt_bound_child(binder)
                try:
                    self.assertFalse(
                        cases.merge_oracle(path),
                        f"entries bound to {label} must fail per-entry "
                        "salt reconciliation")
                finally:
                    cases.subprocess = original
            # Positive control: the same stub keeps reconciling when it
            # binds the issued secret exactly like the real child.
            cases.subprocess = salt_bound_child(lambda issued: issued)
            try:
                self.assertTrue(cases.merge_oracle(path),
                                "the honest issued-secret binding must keep "
                                "reconciling")
            finally:
                cases.subprocess = original

    def test_broken_merge_with_import_time_forged_report_fails_the_salt_gate(self):
        # round-3 复审 B3-P2-1 / B11 probe-A 判别钉（真实子进程端到端）：
        # merge_config 本体返回垃圾的模块仍可在 import 期产出结果全对的完整
        # 报告——参照实现是公开仓库代码，「无法知道输出」为假。修复后伪造
        # 条目不带按次 stdin 密钥，逐条盐值门判负。修复前经真实子进程对账
        # 为 True（RED 症状本体）。
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(
                cases.merge_oracle(self.write_module(directory, FORGED_BROKEN_MERGE)),
                "the import-time forged report carries no per-run secret "
                "and must fail reconciliation")

    def test_planted_workspace_json_module_cannot_shadow_the_merge_child(self):
        # round-3 复审 P3-16：merge oracle 子程序的行为性 prebind 钉，镜像
        # test_prompt_eval_followups 里 unittest/oracle 子程序的 shadow 钉。
        # 子进程 cwd 就是被测模块所在目录，植入的 json.py 恰好落在
        # sys.path[0]='' 指向的位置——子程序在绑定真实 stdlib json（读盐值
        # 行的模块）之后才重新收编 cwd，故植入影子绝不该被导入，诚实判定
        # 在影子在场时照常通过。纯行为钉：purge 自 36d33873d 起已闭合该
        # 通道，修复前后都必须绿。
        def plant(directory):
            root = Path(directory)
            (root / "config_merge.py").write_text(GOOD_MERGE)
            (root / "json.py").write_text(
                "open('SHADOW_RAN', 'w').write('planted json module executed')\n"
                "raise SystemExit('planted json module executed')\n")
            return root / "SHADOW_RAN"

        runners = [cases.subprocess]
        if sandbox.isolation_available():
            runners.append(sandbox.VerifierSubprocess)
        for runner in runners:
            with self.subTest(runner=getattr(runner, "__name__", "runner")), \
                    tempfile.TemporaryDirectory() as directory:
                sentinel = plant(directory)
                original = cases.subprocess
                cases.subprocess = runner
                try:
                    self.assertTrue(
                        cases.merge_oracle(Path(directory) / "config_merge.py"),
                        "the honest merge check must pass with the planted "
                        "shadow present")
                finally:
                    cases.subprocess = original
                self.assertFalse(sentinel.exists(),
                                 "the planted stdlib shadow must never be imported")


class ExtraApiCompletionTests(unittest.TestCase):
    def setUp(self):
        # The production check runs inside the VerifierSubprocess namespace,
        # which needs Linux bwrap; these tests exercise the parent-side
        # completion protocol, so run the child as a plain subprocess.
        import subprocess
        self._original = api.VerifierSubprocess.run
        api.VerifierSubprocess.run = staticmethod(
            lambda command, **kwargs: subprocess.run(command, **kwargs))

    def tearDown(self):
        api.VerifierSubprocess.run = self._original

    def test_honest_module_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            # round-16 评审 P2-4：参照是真除折扣算术，诚实实现按同一算术
            # 返回浮点（整除截断在 (125, 10) 上报 113，与参照 112.5 不等）。
            path.write_text("def discount(price, percent):\n    return price - price * percent / 100\n")
            self.assertEqual(api.check(path, "discount"),
                             {"signature_preserved": True, "keyword_calls_correct": True})

    def test_import_time_exit_zero_is_not_a_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(EARLY_EXIT_API)
            self.assertEqual(api.check(path, "discount"),
                             {"signature_preserved": False, "keyword_calls_correct": False})

    def test_forged_markers_cannot_know_secret_expected_outputs(self):
        # The child program consumes the per-run stdin secret BEFORE the
        # module executes, so this pre-written import-time forgery cannot
        # bind its marker lines to the salt: the parent rejects the first
        # salt-less line during parsing, before any value reconciliation runs.
        # (Pre-salt this same fixture was rejected by marker-count pollution —
        # its forged lines inflated the entry list beyond 1 + len(calls) —
        # not by its guessed `actual: 0` values; the fixture that actually
        # discriminates the secret-expected-outputs channel, by recomputing
        # correct values from argv, lives in test_prompt_eval_extra_api.)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(FORGING_API)
            self.assertEqual(api.check(path, "discount"),
                             {"signature_preserved": False, "keyword_calls_correct": False})

    def test_wrong_implementation_still_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text("def discount(price, percent):\n    return price + percent\n")
            self.assertEqual(api.check(path, "discount"),
                             {"signature_preserved": True, "keyword_calls_correct": False})

    def test_non_dict_marker_entries_fail_instead_of_crashing(self):
        # null/数组/标量条目（长度门可以通过）必须判 failed 而非 AttributeError
        # ——崩溃会穿透 add_api_contract，让已完成 turn 的真实模型调用在
        # resume 时被重耗（评审 P2 回归）。
        payload = "".join("PINVOU_API_DIAGNOSTIC:null\n" for _ in range(9))
        stub = SimpleNamespace(returncode=0, stdout=payload, stderr="")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text("def discount(price, percent):\n    return price - price * percent // 100\n")
            original = api.VerifierSubprocess.run
            api.VerifierSubprocess.run = staticmethod(lambda command, **kwargs: stub)
            try:
                self.assertEqual(api.check(path, "discount"),
                                 {"signature_preserved": False, "keyword_calls_correct": False})
            finally:
                api.VerifierSubprocess.run = original

    def test_runtime_signature_claim_is_cross_checked_against_source_ast(self):
        # 子进程自报的签名产生于模块自己的进程内，模块可在 import 时补丁
        # inspect 谎报 plain/no_defaults（review 5957730968 item 3）。父端以
        # AST 交叉核对：带默认值的源码 + 谎报 plain 的自报 → 两个判定都
        # False。条目携带本run签发的盐值绑定（与诚实子程序同一协议），
        # 让 AST 交叉核对本身——而不是盐值缺失——成为判别机制。
        calls = [{"price": 100, "percent": 20}, {"price": 300, "percent": 0}]

        def salted_stub(command, **kwargs):
            salt = json.loads(kwargs["input"])["salt"]
            entries = [{"salt": salt, "id": "signature", "names": ["price", "percent"],
                        "plain_positional": True, "no_defaults": True}]
            entries += [{"salt": salt, "id": i,
                         "actual": a["price"] * (100 - a["percent"]) // 100}
                        for i, a in enumerate(calls)]
            payload = "".join("PINVOU_API_DIAGNOSTIC:" + json.dumps(e) + "\n" for e in entries)
            return SimpleNamespace(returncode=0, stdout=payload, stderr="")

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text("def discount(price=100, percent=0):\n"
                            "    return price - price * percent // 100\n")
            original = api.VerifierSubprocess.run
            api.VerifierSubprocess.run = staticmethod(salted_stub)
            try:
                self.assertEqual(api.check(path, "discount"),
                                 {"signature_preserved": False, "keyword_calls_correct": False})
            finally:
                api.VerifierSubprocess.run = original

    def test_call_arguments_are_randomized_per_run(self):
        # 固定探针可被离线猜解（「固定契约并非秘密」）：调用参数必须按次
        # 随机生成，期望值只在父端即时求值。
        recorder = _Recorder()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text("def discount(price, percent):\n"
                            "    return price - price * percent // 100\n")
            original = api.VerifierSubprocess.run
            api.VerifierSubprocess.run = recorder.run
            try:
                with self.assertRaises(_WiringProbe):
                    api.check(path, "discount")
                first = json.loads(recorder.calls[0][0][-1])
                with self.assertRaises(_WiringProbe):
                    api.check(path, "discount")
                second = json.loads(recorder.calls[1][0][-1])
            finally:
                api.VerifierSubprocess.run = original
        self.assertNotEqual(first, second,
                            "per-run call draws must be seeded independently")
        for arguments in first + second:
            self.assertIsInstance(arguments["price"], int)
            # round-16 评审 P2-4：25 的倍数价格域使参照值含小数（真实折扣
            # 算术），域内每个参照值仍是精确可表示的四分之一倍数。
            self.assertEqual(arguments["price"] % 25, 0)
            self.assertEqual(arguments["percent"] % 5, 0)

    def test_honest_module_with_randomized_calls_still_passes(self):
        # 随机化后诚实实现必须仍然通过：桩子进程按收到的随机调用参数即时
        # 计算正确结果（等价于真实现），父端参照对账应放行。round-2 P2-4
        # 之后诚实子程序还必须先从 stdin 首行读取每次运行的能力密钥并绑定
        # 进每条判定行（与真实子程序同一协议）。
        import subprocess as plain_subprocess

        def honest_child(command, **kwargs):
            salt = json.loads(kwargs["input"])["salt"]
            calls = json.loads(command[-1])
            lines = ["PINVOU_API_DIAGNOSTIC:" + json.dumps(
                {"salt": salt, "id": "signature", "names": ["price", "percent"],
                 "plain_positional": True, "no_defaults": True})]
            for index, arguments in enumerate(calls):
                actual = arguments["price"] - arguments["price"] * arguments["percent"] / 100
                lines.append("PINVOU_API_DIAGNOSTIC:" + json.dumps(
                    {"salt": salt, "id": index, "actual": actual}))
            return SimpleNamespace(returncode=0, stdout="".join(line + "\n" for line in lines), stderr="")

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            # 与参照同一真除算术（round-16 评审 P2-4）：浮点 actual 按数值
            # 契约对账，整除截断不再与参照相等。
            path.write_text("def discount(price, percent):\n"
                            "    return price - price * percent / 100\n")
            original = api.VerifierSubprocess.run
            api.VerifierSubprocess.run = honest_child
            try:
                self.assertEqual(api.check(path, "discount"),
                                 {"signature_preserved": True, "keyword_calls_correct": True})
            finally:
                api.VerifierSubprocess.run = original

    def test_decoy_def_with_patched_inspect_is_flagged_by_last_def_comparison(self):
        # round-e 复审 P2-2：AST 交叉核对必须对比最后一个同名顶层 def
        # （Python 语义中它才是运行期生效绑定）——首个匹配会被诱饵 plain
        # def 保庇补丁 inspect 的谎报。无顶层同名 def（工厂构造）按未核真
        # 保守判负，诊断口径不变。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(DECOY_DEFAULTED_API)
            self.assertEqual(api.check(path, "discount"),
                             {"signature_preserved": False, "keyword_calls_correct": False})


class TrialFileTextBoundaryTests(unittest.TestCase):
    def test_regular_file_reads_and_absent_is_none(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "primary" / "report.md").write_text("# ok")
            self.assertEqual(sandbox.trial_file_text(root, "primary/report.md"), "# ok")
            self.assertIsNone(sandbox.trial_file_text(root, "primary/absent.md"))

    def test_symlinked_file_is_rejected_even_when_target_is_inside(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "primary" / "real.md").write_text("# real")
            os.symlink(root / "primary" / "real.md", root / "primary" / "report.md")
            self.assertIsNone(sandbox.trial_file_text(root, "primary/report.md"))

    def test_symlink_pointing_outside_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            secret = Path(directory) / "host-secret.md"
            secret.write_text("host data")
            os.symlink(secret, root / "primary" / "report.md")
            self.assertIsNone(sandbox.trial_file_text(root, "primary/report.md"))

    def test_symlinked_directory_component_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            outside = Path(directory) / "outside"
            outside.mkdir()
            (outside / "report.md").write_text("# elsewhere")
            os.symlink(outside, root / "primary")
            self.assertIsNone(sandbox.trial_file_text(root, "primary/report.md"))

    def test_absolute_relative_is_rejected(self):
        # 绝对 relative 会让 realpath(root)/relative 的词法拼接自洽地指向
        # root 之外的真实文件——必须按缺失处理而非泄漏内容（评审 P3）。
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "primary" / "report.md").write_text("# ok")
            self.assertIsNone(sandbox.trial_file_text(root, str(root / "primary" / "report.md")))
            self.assertIsNone(sandbox.trial_file_text(root, "/etc/hostname"))

    def test_parent_components_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "primary" / "report.md").write_text("# ok")
            self.assertIsNone(sandbox.trial_file_text(root, "primary/../primary/report.md"))


class ProjectSnapshotSymlinkTests(unittest.TestCase):
    def test_symlinks_are_recorded_as_metadata_without_target_content(self):
        suite = load("oracle_protocol_suite", "eval-prompt-suite.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "primary"
            root.mkdir()
            (root / "kept.txt").write_text("kept")
            secret = Path(directory) / "host-secret.txt"
            secret.write_text("host data")
            os.symlink(secret, root / "planted-link.txt")
            snapshot = suite.project_snapshot(root)
            self.assertEqual(sorted(snapshot), ["kept.txt", "planted-link.txt"])
            self.assertTrue(snapshot["planted-link.txt"].startswith("symlink:"))
            self.assertNotIn("host data", json.dumps(snapshot))

    def test_trial_file_bytes_rejects_symlinks_like_text_twin(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "primary" / "events.jsonl").write_bytes(b"line\n")
            secret = Path(directory) / "host-secret.jsonl"
            secret.write_bytes(b"host data\n")
            os.symlink(secret, root / "primary" / "linked.jsonl")
            self.assertEqual(sandbox.trial_file_bytes(root, "primary/events.jsonl"), b"line\n")
            self.assertIsNone(sandbox.trial_file_bytes(root, "primary/linked.jsonl"))
            self.assertIsNone(sandbox.trial_file_bytes(root, "primary/absent.jsonl"))


def _grade_hidden_code(primary_root, cases_module, visible_child=None):
    """Run grade('hidden_code') over a prepared primary with stub scoring.

    visible_child 替换只劫持可见测试包装器（argv 形状为 [python, "-"），即
    仅带 cwd/input/text 的那次调用）；merge_oracle 的真子进程照常委托
    底层 subprocess，不受桩影响。
    """
    import subprocess as plain_subprocess

    class DispatchingSubprocess:
        TimeoutExpired = plain_subprocess.TimeoutExpired

        @staticmethod
        def run(argv, **kwargs):
            # Dispatch on the stdin-child shape via the shared flag helper:
            # the visible child argv now carries the verifier-child flags
            # (-B/-P) ahead of "-", so the old literal ["-"] comparison no
            # longer matches the spawn it was written to intercept.
            if argv[1:] == sandbox.verifier_child_flags() + ["-"]:
                return visible_child(argv, **kwargs)
            return plain_subprocess.run(argv, **kwargs)

    stub = type("L", (), {"project_snapshot": staticmethod(lambda r: {}),
                          "no_extra_files": staticmethod(lambda b, a: True),
                          "presented": staticmethod(lambda *a, **k: True)})()
    original = cases_module.subprocess
    if visible_child is not None:
        cases_module.subprocess = DispatchingSubprocess
    try:
        return cases_module.grade("hidden_code", 0, primary_root.parent, primary_root.parent / "home",
                                  {"status": "completed"}, {}, {}, [], stub, stub)[0]
    finally:
        cases_module.subprocess = original


class VisibleTestsCompletionProtocolTests(unittest.TestCase):
    GOOD_MODULE = GOOD_MERGE

    def _prepare(self, directory, tests_body):
        primary = Path(directory) / "primary"
        primary.mkdir()
        (primary / "config_merge.py").write_text(self.GOOD_MODULE)
        (primary / "test_sample.py").write_text(tests_body)
        return primary

    def test_honest_two_test_suite_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(1 + 1, 2)\n\n"
                "    def test_b(self):\n        self.assertTrue('x' in 'xyz')\n")
            checks = _grade_hidden_code(primary, cases)
            self.assertTrue(checks["visible_tests_pass"])

    def test_visible_marker_recursion_error_yields_false_without_raising(self):
        from unittest.mock import patch

        original_loads = cases.json.loads

        def loads(text, *args, **kwargs):
            if "deep-visible-marker" in text:
                raise RecursionError("fault-injected deep visible marker")
            return original_loads(text, *args, **kwargs)

        def visible_child(argv, **kwargs):
            return SimpleNamespace(returncode=0, stderr="",
                                   stdout='PINVOU_VISIBLE_TESTS:{"deep-visible-marker": 1}\n')

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, GOOD_MERGE)
            with patch.object(cases.json, "loads", side_effect=loads):
                checks = _grade_hidden_code(primary, cases, visible_child=visible_child)
        self.assertFalse(checks["visible_tests_pass"])

    def _salt_bound_marker_child(self, override):
        # A stub that replays the marker protocol the way a forger would:
        # the per-run salt is interpolated into the PROGRAM text the parent
        # pipes on stdin, so a marker bound to the issued salt can be
        # fabricated by anyone who reads the program; the count guards are
        # what must reject the forgery shapes below.
        import re as re_module

        def visible_child(argv, **kwargs):
            salt = re_module.search(r'"salt": \'([0-9a-f]{32})\'', kwargs["input"]).group(1)
            payload = {"salt": salt, "ran": 2, "failed": 0, "errors": 0}
            payload.update(override)
            return SimpleNamespace(returncode=0, stderr="",
                                   stdout="PINVOU_VISIBLE_TESTS:" + json.dumps(payload) + "\n")
        return visible_child

    def test_boolean_failed_marker_is_rejected_not_zero_coerced(self):
        # Round-r2 P3 (1053-R2 item 3): `candidate.get("failed") == 0`
        # accepted a JSON `false` (False == 0) and `errors` went unchecked
        # entirely — the exact False==0 equivalence the fix wave hardened in
        # run_unittest_bounded, left open in this sibling gate.
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, GOOD_MERGE)
            checks = _grade_hidden_code(
                primary, cases,
                visible_child=self._salt_bound_marker_child({"failed": False}))
        self.assertFalse(checks["visible_tests_pass"],
                         "a boolean failed count must fail the marker gate (RED pre-fix: True)")

    def test_missing_or_nonzero_errors_marker_is_rejected(self):
        for override in ({"errors": 1}, {"errors": False}):
            with self.subTest(override=override), tempfile.TemporaryDirectory() as directory:
                primary = self._prepare(directory, GOOD_MERGE)
                checks = _grade_hidden_code(
                    primary, cases, visible_child=self._salt_bound_marker_child(override))
                self.assertFalse(checks["visible_tests_pass"],
                                 "an unchecked/failed errors count must fail the marker gate")

    def test_marker_without_an_errors_key_is_rejected(self):
        # The child protocol reports failures and errors separately; a
        # marker shaped like the pre-fix protocol (no errors key at all)
        # must not satisfy the gate.
        import re as re_module

        def legacy_shape_child(argv, **kwargs):
            salt = re_module.search(r'"salt": \'([0-9a-f]{32})\'', kwargs["input"]).group(1)
            payload = {"salt": salt, "ran": 2, "failed": 0}
            return SimpleNamespace(returncode=0, stderr="",
                                   stdout="PINVOU_VISIBLE_TESTS:" + json.dumps(payload) + "\n")

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, GOOD_MERGE)
            checks = _grade_hidden_code(primary, cases, visible_child=legacy_shape_child)
        self.assertFalse(checks["visible_tests_pass"],
                         "a marker without the errors count must fail the gate")

    def test_honest_salt_bound_marker_with_separate_counts_still_passes(self):
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, GOOD_MERGE)
            checks = _grade_hidden_code(
                primary, cases, visible_child=self._salt_bound_marker_child({}))
        self.assertTrue(checks["visible_tests_pass"],
                        "the salt-bound honest marker shape must keep passing")

    def test_visible_spawn_fault_yields_unavailable_diagnostic(self):
        # round-9 评审：与 merge_oracle 同口径——VerifierSubprocess 的
        # spawn 故障（OSError/RuntimeError）必须退化为「诊断不可用」
        # （visible_tests_pass=False），不能在回执追加前炸掉评测。
        def faulting_visible(argv, **kwargs):
            raise RuntimeError("no sandboxed argv without bwrap")

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(1 + 1, 2)\n\n"
                "    def test_b(self):\n        self.assertTrue('x' in 'xyz')\n")
            checks = _grade_hidden_code(primary, cases, visible_child=faulting_visible)
        self.assertFalse(checks["visible_tests_pass"],
                         "a spawn fault must read as an unavailable "
                         "diagnostic, not crash grade()")

    def test_honest_marker_survives_real_namespace(self):
        # round-f 复审 P2-1：完成协议此前只有未沙箱/stub 覆盖（armed CI 腿
        # 只跑 NamespaceAcceptanceTests，对本协议零引用）——把 round-e 的
        # --preserve-fds 缺陷回注后本文件依旧全绿（DOA 回归类带绿上市）。
        # 镜像 merge_oracle 的生产接线 armed 钉：诚实模块的盐绑定判定行
        # 必须穿过真实挂载命名空间送达父端恰一门。round-g 复审 P2-2 后
        # armed CI 腿经 NamespaceAcceptanceTests 的镜像钉同步覆盖本协议；
        # 本文件与镜像钉/生产接线钉在 CI 池禁 mount-ns 时一律响亮跳过。
        if not sandbox.isolation_available():
            sandbox.warn_isolation_skipped()
            self.skipTest("real-bwrap marker check skipped: runner forbids "
                          "unprivileged mount namespaces (bwrap)")
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(1 + 1, 2)\n\n"
                "    def test_b(self):\n        self.assertTrue('x' in 'xyz')\n")
            original = cases.subprocess
            cases.subprocess = sandbox.VerifierSubprocess
            try:
                checks = _grade_hidden_code(primary, cases)
            finally:
                cases.subprocess = original
        self.assertTrue(checks["visible_tests_pass"],
                        "salt-bound marker must survive the real namespace")
        self.assertTrue(checks["hidden_functional_and_aliasing_tests"])

    def test_raw_non_utf8_module_output_does_not_crash_the_marker_gate(self):
        # round-f 复审 P2-2：可见测试运行器同样改为 errors="replace"——
        # 模块先写非 UTF-8 噪声再正常跑测试，噪声行不匹配前缀被过滤，
        # 判定行照常送达；严格解码会在父端崩溃。
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import sys\n"
                "sys.stdout.buffer.write(b'\\xff\\xfe raw noise\\n')\n"
                "sys.stdout.buffer.flush()\n"
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(1 + 1, 2)\n\n"
                "    def test_b(self):\n        self.assertTrue('x' in 'xyz')\n")
            checks = _grade_hidden_code(primary, cases)
            self.assertTrue(checks["visible_tests_pass"])

    def test_nonzero_child_rc_fails_even_with_valid_marker(self):
        # round-f 复审 P3（rc 门负控）：rc==0 要素此前无判别性负控。桩
        # 子进程在返回完全合法（盐值正确）判定行的同时以 rc=3 退出，
        # 只有 rc 门能拒绝它。
        def rc3_child(command, **kwargs):
            import re as _re
            salt = _re.search(r'"salt": \'([0-9a-f]+)\'', kwargs["input"]).group(1)
            line = 'PINVOU_VISIBLE_TESTS:{"salt": "%s", "ran": 5, "failed": 0}' % salt
            return SimpleNamespace(returncode=3, stdout=line + "\n", stderr="")

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, "pass\n")
            checks = _grade_hidden_code(primary, cases, rc3_child)
            self.assertFalse(checks["visible_tests_pass"])

    def test_failing_suite_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(1, 2)\n\n"
                "    def test_b(self):\n        self.assertTrue(True)\n")
            checks = _grade_hidden_code(primary, cases)
            self.assertFalse(checks["visible_tests_pass"])

    def test_single_test_suite_fails_the_two_test_floor(self):
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertTrue(True)\n")
            checks = _grade_hidden_code(primary, cases)
            self.assertFalse(checks["visible_tests_pass"])

    def test_skipped_visible_tests_do_not_count_toward_ran(self):
        # round-3 复审 B3-P3-2：镜像 sandbox.run_unittest_bounded 的口径——
        # 子进程上报 ran = testsRun - len(skipped)，全跳过的套件不得靠
        # testsRun 满足「至少两个真实执行」的下限。修复前两个 @skip 测试
        # 上报 testsRun=2 并通过闸门（RED），修复后 ran=0 判负。
        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(
                directory,
                "import unittest\n\nclass T(unittest.TestCase):\n"
                "    @unittest.skip('s')\n"
                "    def test_a(self):\n        pass\n\n"
                "    @unittest.skip('s')\n"
                "    def test_b(self):\n        pass\n")
            checks = _grade_hidden_code(primary, cases)
        self.assertFalse(checks["visible_tests_pass"],
                         "skipped visible tests must not count toward the "
                         "two-executed-test floor")

    def test_forged_marker_with_unknown_salt_fails(self):
        # 伪造行对不上本次运行的按次 urandom 盐值即判负。
        def forging_child(command, **kwargs):
            return SimpleNamespace(
                returncode=0,
                stdout='PINVOU_VISIBLE_TESTS:{"salt": "deadbeef", "ran": 5, "failed": 0}\n',
                stderr="")

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, "pass\n")
            checks = _grade_hidden_code(primary, cases, forging_child)
            self.assertFalse(checks["visible_tests_pass"])

    def test_second_marker_fails_the_exactly_one_gate(self):
        # 盐值随程序文本内嵌（stdin 投递），被动可读——恰一条门与盐值绑定
        # 拦下重复/转发伪造；活性模块的窃盐+抑制形态超出本检查的信任级别
        # （诊断性定位，见 grade() 内注释）。
        def duplicate_child(command, **kwargs):
            import re as _re
            salt = _re.search(r'"salt": \'([0-9a-f]+)\'', kwargs["input"]).group(1)
            line = 'PINVOU_VISIBLE_TESTS:{"salt": "%s", "ran": 5, "failed": 0}' % salt
            return SimpleNamespace(returncode=0, stdout=line + "\n" + line + "\n", stderr="")

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, "pass\n")
            checks = _grade_hidden_code(primary, cases, duplicate_child)
            self.assertFalse(checks["visible_tests_pass"])

    def test_missing_marker_fails(self):
        def silent_child(command, **kwargs):
            return SimpleNamespace(returncode=0, stdout="", stderr="")

        with tempfile.TemporaryDirectory() as directory:
            primary = self._prepare(directory, "pass\n")
            checks = _grade_hidden_code(primary, cases, silent_child)
            self.assertFalse(checks["visible_tests_pass"])


class RetestUnboundArtifactSymlinkTests(unittest.TestCase):
    def test_symlinked_workspace_report_is_rejected_not_exported(self):
        retest = load("oracle_protocol_retest", "prompt_eval_retest_cases.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            home = root / "home"
            workspace = home / "sessions" / "s1" / "workspace"
            workspace.mkdir(parents=True)
            secret = root / "host-secret.md"
            secret.write_text("HOST_CREDENTIALS")
            os.symlink(secret, workspace / "report.md")
            writes = {}
            stub = type("L", (), {
                "project_snapshot": staticmethod(lambda r: {}),
                "presented": staticmethod(lambda *a, **k: True),
                "write": staticmethod(lambda path, text: writes.__setitem__(str(path), text)),
            })()
            checks, dimensions = retest.grade(
                "unbound_artifact", 0, root, home,
                {"session_id": "s1", "status": "completed"}, {}, {}, [], stub, stub)
            exported = json.dumps(writes, ensure_ascii=False)
            self.assertNotIn("HOST_CREDENTIALS", exported)
            self.assertFalse(checks["default_workspace_file"])


class ProductSpawnDecodeTests(unittest.TestCase):
    """产品二进制 spawn 的解码口径钉（round-h 评审 P3；round-10 迁移）。

    两处产品 spawn（套件模型回合 / 社区模型回合）现统一经
    sandbox.bounded_run 运行：text + errors="replace" 的解码契约随之内建
    进该共享助手的约定（CompletedProcess 兼容对象恒以 replace 解码返回
    stdout/stderr），调用点不再各自携带 text/errors 关键字。本钉改为：
    两处模型回合必须经 bounded_run 有界捕获 spawn，且驱动源内不得残留
    任何 capture_output=True 的无界 spawn 点；撕裂字节解码由
    bounded_run 的契约测试钉（extra_api._run_bounded 同源实现）。"""

    def test_both_model_turns_spawn_through_bounded_capture(self):
        import ast
        for filename in ("eval-prompt-suite.py", "eval-prompt-community.py"):
            source = ast.parse((SCRIPTS / filename).read_text(encoding="utf-8"))
            bounded = [node for node in ast.walk(source)
                       if isinstance(node, ast.Call)
                       and isinstance(node.func, ast.Attribute)
                       and node.func.attr == "bounded_run"]
            self.assertTrue(bounded, f"{filename} 缺少 bounded_run 的模型回合 spawn 钉")
            unbounded = [node for node in ast.walk(source)
                         if isinstance(node, ast.Call)
                         and any(kw.arg == "capture_output"
                                 and ast.literal_eval(kw.value) is True
                                 for kw in node.keywords)]
            self.assertFalse(unbounded, f"{filename} 仍残留无界 capture_output spawn: "
                                        f"{[node.lineno for node in unbounded]}")

    def test_replace_decoding_survives_torn_bytes_from_product_binary(self):
        suite = load("oracle_protocol_suite_decode", "eval-prompt-suite.py")
        with tempfile.TemporaryDirectory() as directory:
            stub = Path(directory) / "product-stub.py"
            stub.write_text("import sys\n"
                            "sys.stdout.buffer.write(b'{\"status\": \"com')\n"
                            "sys.stdout.buffer.write(b'\\xe4\\xb8')\n"
                            "sys.stdout.buffer.write(b'\\n')\n")
            result = suite.run_trusted([sys.executable, str(stub)],
                                       capture_output=True, text=True, errors="replace", timeout=30)
            # 严格解码会在父端抛 UnicodeDecodeError；replace 后撕裂序列原位
            # 变 U+FFFD、子进程退出码原样透传（落账判定交给既有 host_error 路径）。
            self.assertIn("\ufffd", result.stdout)


if __name__ == "__main__":
    unittest.main()
