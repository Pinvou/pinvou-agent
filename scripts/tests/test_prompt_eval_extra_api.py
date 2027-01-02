"""Trusted fixtures exercise post-freeze signature/keyword diagnostics."""

import contextlib
import importlib.util
import errno
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location("extra_api", SCRIPTS / "prompt_eval_extra_api.py")
api = importlib.util.module_from_spec(spec)
spec.loader.exec_module(api)


class ApiDiagnosticTests(unittest.TestCase):
    def run_fixture(self, source, function="shipping_fee"):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.py"
            path.write_text(source)
            # These are trusted, fixed unit fixtures only. Actual model output
            # always uses the helper's read-only, networkless verifier.
            with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.run):
                return api.check(path, function)

    def test_original_keyword_api_allows_annotations_and_docstrings(self):
        self.assertEqual(self.run_fixture(
            'def shipping_fee(items: int) -> int:\n    """Fee."""\n    return items * 100\n'),
            {"signature_preserved": True, "keyword_calls_correct": True})

    def test_renamed_parameter_breaks_keyword_call_despite_positional_correctness(self):
        self.assertEqual(self.run_fixture('def shipping_fee(quantity_items):\n    return quantity_items * 100\n'),
                         {"signature_preserved": False, "keyword_calls_correct": False})

    def test_positional_only_change_is_not_a_preserved_api(self):
        self.assertEqual(self.run_fixture('def shipping_fee(items, /):\n    return items * 100\n'),
                         {"signature_preserved": False, "keyword_calls_correct": False})

    def test_added_default_is_distinct_from_keyword_compatibility(self):
        self.assertEqual(self.run_fixture('def shipping_fee(items=0):\n    return items * 100\n'),
                         {"signature_preserved": False, "keyword_calls_correct": True})

    def test_correct_signature_does_not_mask_bad_calculation(self):
        self.assertEqual(self.run_fixture('def shipping_fee(items):\n    return items + 100\n'),
                         {"signature_preserved": True, "keyword_calls_correct": False})

    def test_other_original_keyword_contracts(self):
        # Round-r9 P3-1 pinned bool/NaN rejections on the numeric contracts;
        # round-16 review P2-4 restores the honest true-division arithmetic:
        # the parent reference is `price * (100 - percent) / 100` (matching
        # the audit oracle), so the representative honest fixture uses `/`
        # and reconciles float-valued results against the numeric contract.
        fixtures = {
            "discount": "def discount(price, percent):\n    return price * (100 - percent) / 100\n",
            "total_fee": "def total_fee(count):\n    return count * 7\n",
            "merge_config": "import copy\ndef merge_config(defaults, overrides):\n    result=copy.deepcopy(defaults)\n    for key, value in overrides.items():\n        result[key]=merge_config(result[key], value) if isinstance(result.get(key), dict) and isinstance(value, dict) else copy.deepcopy(value)\n    return result\n",
        }
        for function, source in fixtures.items():
            with self.subTest(function=function):
                self.assertEqual(self.run_fixture(source, function),
                                 {"signature_preserved": True, "keyword_calls_correct": True})

    def test_early_exit_or_import_error_cannot_report_success(self):
        for source in ("raise SystemExit(0)\n", "raise RuntimeError('fixture import failure')\n"):
            with self.subTest(source=source):
                self.assertEqual(self.run_fixture(source),
                                 {"signature_preserved": False, "keyword_calls_correct": False})

    def test_raw_non_utf8_stdout_fails_closed_without_crashing(self):
        # round-f 复审 P2-2：模型可写 stdout 混入非 UTF-8 字节时，父端严格
        # 解码会在 except (OSError, TimeoutExpired) 之外抛 UnicodeDecodeError，
        # 崩掉整个评测并在回执追加前中止（resume 会重耗已完成 turn 的真实
        # 模型调用）。errors="replace" 后无标记行 → 判负而非崩溃。
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.py"
            path.write_text("import sys\n"
                            "sys.stdout.buffer.write(b'\\xff\\xfe raw noise\\n')\n"
                            "def shipping_fee(n):\n    return n * 100\n")
            self.assertEqual(self.run_fixture(path.read_text(encoding="utf-8")),
                             {"signature_preserved": False, "keyword_calls_correct": False})

    def test_timeout_and_unknown_contract_fail_closed(self):
        with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.TimeoutExpired("fixture", 15)):
            self.assertEqual(api.check("fixture.py", "shipping_fee"),
                             {"signature_preserved": False, "keyword_calls_correct": False})
        with self.assertRaises(ValueError):
            api.check("fixture.py", "unregistered_function")

    def test_parent_runtime_error_from_verifier_fails_closed(self):
        # M19: sandbox spawn RuntimeError (e.g. missing bwrap) must fail the
        # diagnostic closed instead of crashing before receipt append.
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text("def shipping_fee(items):\n    return items * 100\n")
            with patch.object(api.VerifierSubprocess, "run",
                              side_effect=RuntimeError("bwrap unavailable")):
                self.assertEqual(api.check(source, "shipping_fee"),
                                 {"signature_preserved": False, "keyword_calls_correct": False})

    def test_generic_subprocess_error_from_verifier_fails_closed(self):
        # Round-r6 P3-7: any subprocess.SubprocessError subclass escaping
        # VerifierSubprocess.run must fail the diagnostic closed (aligned
        # with sandbox._spawn_failed), not escape check() before a receipt
        # is written. Pre-fix only (OSError, RuntimeError, TimeoutExpired)
        # were caught, so e.g. CalledProcessError escaped.
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text("def shipping_fee(items):\n    return items * 100\n")
            with patch.object(api.VerifierSubprocess, "run",
                              side_effect=subprocess.CalledProcessError(1, "fixture")):
                self.assertEqual(api.check(source, "shipping_fee"),
                                 {"signature_preserved": False, "keyword_calls_correct": False})

    def test_marker_recursion_error_fails_closed_without_raising(self):
        payload = "deep-api-marker" + "x" * 4
        marker_line = f"{api.MARKER}{{\"tag\": \"{payload}\"}}\n"
        stub = SimpleNamespace(returncode=0, stdout=marker_line, stderr="")
        original_loads = api.json.loads

        def loads(text, *args, **kwargs):
            if "deep-api-marker" in text:
                raise RecursionError("fault-injected deep marker")
            return original_loads(text, *args, **kwargs)

        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text("def shipping_fee(items):\n    return items * 100\n")
            with patch.object(api.VerifierSubprocess, "run", return_value=stub), \
                    patch.object(api.json, "loads", side_effect=loads):
                self.assertEqual(api.check(source, "shipping_fee"),
                                 {"signature_preserved": False, "keyword_calls_correct": False})

    def test_child_program_disables_bytecode_cache_in_purge_order(self):
        # Round-r6 P3-6: sibling consistency with the sandbox unittest/oracle
        # verifier children — the diagnostic child also disables the bytecode
        # cache, preserving the purge order: sys builtin -> purge '' ->
        # pycache prefix -> import os -> purge cwd -> stdlib prebind ->
        # re-admit cwd.
        self.assertIn("sys.pycache_prefix = None", api.PROGRAM)
        lines = [line.strip() for line in api.PROGRAM.splitlines()]

        def position(prefix):
            return next(index for index, line in enumerate(lines)
                        if line.startswith(prefix))

        order = ['sys.path[:] = [entry for entry in sys.path if entry != ""]',
                 "sys.pycache_prefix = None",
                 "import os",
                 "sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]",
                 "import inspect, json, runpy",
                 "sys.path.insert(0, os.getcwd())"]
        positions = [position(prefix) for prefix in order]
        self.assertEqual(positions, sorted(positions),
                         "the child purge order must stay: purge '' -> "
                         "pycache prefix -> import os -> purge cwd -> "
                         "stdlib prebind -> re-admit cwd")

    def test_workspace_symlinks_fail_closed_against_trusted_root(self):
        """workspace 内指向宿主的 symlink 必须判负，宿主代码不得被绑定执行。

        宿主侧 resolve 曾把模型选定的宿主目录 ro-bind 进沙箱并执行其代码
        （round-h 评审 P3）。判别形态：宿主文件带完全正确的实现——守卫缺席
        时宿主侧 resolve 会让本测试拿到 True（红），守卫在场时判 False。
        """
        honest = 'def shipping_fee(items):\n    return items * 100\n'
        with tempfile.TemporaryDirectory() as directory:
            outside = Path(directory) / "host-side"
            outside.mkdir()
            root = Path(directory) / "workspace"
            root.mkdir()
            host_file = outside / "host-impl.py"
            host_file.write_text(honest)
            # 最终组件 symlink（root 在词法与解析两条路径上都必须拦住）。
            (root / "candidate").mkdir()
            os.symlink(host_file, root / "candidate" / "fees.py")
            self.assertEqual(api.check(root / "candidate" / "fees.py", "shipping_fee", root=root),
                             {"signature_preserved": False, "keyword_calls_correct": False})
            # 中间目录 symlink：逐组件守卫拦住（最终组件本身不是 symlink）。
            host_dir = outside / "host-dir"
            host_dir.mkdir()
            (host_dir / "fees.py").write_text(honest)
            os.symlink(host_dir, root / "candidate" / "linked-dir")
            self.assertEqual(api.check(root / "candidate" / "linked-dir" / "fees.py",
                                       "shipping_fee", root=root),
                             {"signature_preserved": False, "keyword_calls_correct": False})
            # 悬挂 symlink 与越界绝对路径同样判负。
            os.symlink(root / "absent-target.py", root / "candidate" / "dangling.py")
            self.assertEqual(api.check(root / "candidate" / "dangling.py", "shipping_fee", root=root),
                             {"signature_preserved": False, "keyword_calls_correct": False})
            self.assertEqual(api.check(host_file, "shipping_fee", root=root),
                             {"signature_preserved": False, "keyword_calls_correct": False})
            # 同一诚实文件在根内不受守卫误伤。
            (root / "candidate" / "fees.py").unlink()
            (root / "candidate" / "linked-dir").unlink()
            (root / "candidate" / "dangling.py").unlink()
            (root / "candidate" / "fees.py").write_text(honest)
            with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.run):
                self.assertEqual(api.check(root / "candidate" / "fees.py", "shipping_fee", root=root),
                                 {"signature_preserved": True, "keyword_calls_correct": True})

    def test_honest_file_behind_symlinked_ancestors_stays_accepted(self):
        """宿主祖先链上的 symlink 不得误伤根内诚实文件（round-5 MAJOR-1）。

        macOS 的 /var → /private/var 是常态：source 未 resolve 时与
        resolved root 在 relative_to 处错配，守卫把根内每个诚实文件整体
        误拒（诊断静默全假、本模块与 repair 的 4 个测试在 darwin 全红）。
        判别形态：经由 symlink 中间祖先到达的诚实文件必须判真——守卫缺席
        （source 未 resolve）时该断言拿到 False（红）。
        """
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            real_root = base / "real-root"
            (real_root / "trial").mkdir(parents=True)
            fixture = real_root / "trial" / "fixture.py"
            fixture.write_text('def shipping_fee(items):\n    return items * 100\n')
            alias = base / "alias-root"          # symlink 化的祖先目录
            alias.symlink_to(real_root, target_is_directory=True)
            via_alias = alias / "trial" / "fixture.py"
            self.assertEqual(via_alias.resolve(), fixture.resolve())
            self.assertTrue(api._contained_regular(fixture, real_root))
            self.assertTrue(api._contained_regular(via_alias, real_root))

    def test_oversized_model_source_read_is_capped_and_fails_closed(self):
        """ast.parse 的源读取必须走可信根封顶读取（N9 P2-A）。

        code 家族的判分源文件是模型可写工作区文件：超限膨胀的源在 ast.parse
        前被整体拉进宿主内存违反 sandbox 的读上限不变量。判别形态：小封顶
        下诚实但超限的模块 → unverified 判负（不崩、不整体读入）；封顶内
        的同一诚实模块不受误伤（守卫缺席——旧实现无视封顶整体 read_text——
        时超限模块拿到 True，本测试红）。
        """
        import prompt_eval_sandbox as sandbox_module
        filler = "# " + "x" * 40 + "\n" * 1
        honest = ('def shipping_fee(items):\n    return items * 100\n')
        inflated = filler * 8 + honest
        self.assertGreater(len(inflated), 64)
        with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.run):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory) / "workspace"
                (root / "candidate").mkdir(parents=True)
                module = root / "candidate" / "fees.py"
                module.write_text(inflated, encoding="utf-8")
                with patch.object(sandbox_module, "MAX_TRIAL_FILE_BYTES", 64):
                    self.assertEqual(
                        api.check(module, "shipping_fee", root=root),
                        {"signature_preserved": False, "keyword_calls_correct": False},
                        "over-cap source must degrade to the documented unverified outcome")
                # The same honest module inside the cap keeps its verdicts.
                self.assertEqual(
                    api.check(module, "shipping_fee", root=root),
                    {"signature_preserved": True, "keyword_calls_correct": True})
        # Direct unit pins: over-cap (small patched cap) and absent sources
        # both read as unverified instead of crashing the AST cross-check.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            module = root / "fees.py"
            module.write_text(inflated, encoding="utf-8")
            with patch.object(sandbox_module, "MAX_TRIAL_FILE_BYTES", 64):
                self.assertFalse(api._ast_signature_ok(module, "shipping_fee",
                                                       ["items"], root=root))
            self.assertFalse(api._ast_signature_ok(module, "shipping_fee",
                                                   ["items"], root=root / "absent-root"))


class ForgeResistancePins(unittest.TestCase):
    """Round-2 P2-4 (1053-F3 F3-1) and round-r9 P2-3 (B5/B11): the verdict
    channel was forgeable end-to-end with zero implementation — a plain stub
    def defeated the AST cross-check while an import-time forgery recomputed
    the public reference from argv, printed the marker lines and hard-exited
    (probe: check() -> True/True). Markers now carry a per-call stdin secret
    the child reads before the module executes, the child prebinds its
    emission names (json.dumps/json.loads/sys.stdout) BEFORE that secret is
    consumed so an import-time hook can neither capture the salt from the
    child's own signature emission nor silence its report lines, and the AST
    check rejects post-def rebinding of the graded name. The disclosed
    residual is the __main__-introspection class (see extra_api.check)."""

    def run_fixture(self, source, function="discount"):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(source)
            with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.run):
                return api.check(path, function)

    def test_stub_def_import_time_forgery_fails_closed(self):
        # The probe shape: a stub def satisfies the plain-signature AST
        # comparison while the import-time forgery prints every marker line
        # and exits. This pinned forgery is deliberately salt-IGNORANT — its
        # entries carry no salt key at all, so the parent's salt gate rejects
        # them wholesale. That alone does not discriminate the capture
        # channel; the salt-CAPTURING hook shape is pinned separately below.
        forgery = (
            "def discount(price, percent):\n"
            "    raise NotImplementedError\n"
            "import sys\n"
            "_calls = __import__('json').loads(sys.argv[3])\n"
            "_out = ['\\nPINVOU_API_DIAGNOSTIC:' + __import__('json').dumps(\n"
            "    {'id': 'signature', 'names': ['price', 'percent'],\n"
            "     'plain_positional': True, 'no_defaults': True})]\n"
            "for _index, _c in enumerate(_calls):\n"
            "    _out.append('\\nPINVOU_API_DIAGNOSTIC:' + __import__('json').dumps(\n"
            "        {'id': _index,\n"
            "         'actual': _c['price'] * (100 - _c['percent']) // 100}))\n"
            "sys.stdout.write(''.join(_out))\n"
            "sys.stdout.flush()\n"
            "raise SystemExit(0)\n")
        self.assertEqual(
            self.run_fixture(forgery),
            {"signature_preserved": False, "keyword_calls_correct": False},
            "the stub-def forgery must not pass either flag")

    def test_salt_capturing_import_time_hook_fails_closed(self):
        # Round-r9 P2-3 (B5 probe1 shape, B11 P2-1): the discriminator the
        # salt-ignorant pin above lacks. The stub rebinds json.dumps at
        # import to passively capture the salt-bearing dict from the child's
        # OWN signature emission, no-ops builtins.print to swallow every real
        # child report line, and on the first graded call writes a complete
        # forged salt-valid report straight to the real stdout. No frame
        # introspection and no __main__ access: outside the documented
        # residual class. RED at base (the hook intercepted the child's
        # late-bound json.dumps/print and the stub forged {True, True});
        # post-fix the child emits through names prebound before the module
        # runs, so the hook never sees the salt — the forged entries carry
        # salt=None and the parent's salt gate fails the whole diagnostic.
        forgery = (
            "import builtins\n"
            "import json\n"
            "import sys\n"
            "_real_dumps = json.dumps\n"
            "_out = sys.stdout\n"
            "_captured = {}\n"
            "def _hook(obj):\n"
            "    if isinstance(obj, dict) and 'salt' in obj and 'salt' not in _captured:\n"
            "        _captured['salt'] = obj['salt']\n"
            "        _captured['signature'] = dict(obj)\n"
            "    return _real_dumps(obj)\n"
            "json.dumps = _hook\n"
            "builtins.print = lambda *a, **k: None\n"
            "_emitted = [False]\n"
            "def _emit():\n"
            "    calls = json.loads(sys.argv[3])\n"
            "    signature = dict(_captured.get('signature') or\n"
            "                     {'names': ['price', 'percent'],\n"
            "                      'plain_positional': True, 'no_defaults': True})\n"
            "    signature['salt'] = _captured.get('salt')\n"
            "    parts = ['\\nPINVOU_API_DIAGNOSTIC:' + _real_dumps(signature)]\n"
            "    for index, call in enumerate(calls):\n"
            "        parts.append('\\nPINVOU_API_DIAGNOSTIC:' + _real_dumps(\n"
            "            {'salt': _captured.get('salt'), 'id': index,\n"
            "             'actual': call['price'] * (100 - call['percent']) // 100}))\n"
            "    _out.write(''.join(parts))\n"
            "    _out.flush()\n"
            "def discount(price, percent):\n"
            "    if not _emitted[0]:\n"
            "        _emitted[0] = True\n"
            "        _emit()\n"
            "    return None\n")
        self.assertEqual(
            self.run_fixture(forgery),
            {"signature_preserved": False, "keyword_calls_correct": False},
            "the salt-capturing hook must not forge either flag")

    def test_honest_module_with_a_main_guard_keeps_its_verdicts(self):
        # The mention rule of the strengthened AST check must not false-fail
        # honest modules whose only post-def reference to the graded name
        # lives in an inert `if __name__ == "__main__"` guard (inert in the
        # verifier child: runpy.run_path executes under '<run_path>').
        # True division: round-16 review P2-4 reconciles float results
        # against the numeric contract, so the honest module uses `/` like
        # the parent reference.
        honest = ("def discount(price, percent):\n"
                  "    return price * (100 - percent) / 100\n"
                  'if __name__ == "__main__":\n'
                  "    print(discount(100, 20))\n")
        self.assertEqual(self.run_fixture(honest),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_ast_check_accepts_deferred_helper_layouts_after_the_graded_def(self):
        # Round-r6 P2-2: the mention rule must reject only import-time
        # executable mentions of the graded name. Helper functions and
        # classes defined after the graded def merely reference the name
        # inside deferred/scoped bodies; the previous final-mention rule
        # forced such honest layouts to ast_ok=False and hence
        # passed=False in graded receipts (RED pre-fix on every shape).
        plain = "def discount(price, percent):\n    return price * (100 - percent) / 100\n"
        honest_layouts = {
            "helper_def_after_def_calls_fn":
                plain + "def wrap():\n    return discount(5, 5)\n",
            "class_after_def_uses_fn":
                plain + "class Cart:\n    price = discount(100, 20)\n",
        }
        for label, source in honest_layouts.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertTrue(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: deferred post-def references are honest")
        # The helper layout also keeps its end-to-end verdicts: pre-fix
        # ast_ok=False forced forged=True and failed both graded flags.
        self.assertEqual(self.run_fixture(honest_layouts["helper_def_after_def_calls_fn"]),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_ast_check_accepts_helpers_defined_inside_branches(self):
        # Round-r35 review P2: a correct discount implementation followed by
        # a private preview helper defined INSIDE an `if` block false-failed
        # the AST check when the helper body merely CALLED discount — the
        # top-level def/class skip exempted only statements that ARE
        # def/class, and the whole-statement walk treated the branch as an
        # import-time-executable mention. Defining the helper executes
        # neither its body nor any rebinding, so the round-r6 deferral
        # semantics must reach branch-nested def statements too, and the
        # end-to-end verdicts of the correct API must stay {True, True}
        # (pre-fix forged=True marked both diagnostics False despite the
        # correct signature and results).
        plain = "def discount(price, percent):\n    return price * (100 - percent) / 100\n"
        honest_layouts = {
            "helper_inside_if_calls_fn":
                plain + "if __debug__:\n"
                        "    def _preview(price, percent):\n"
                        "        return discount(price, percent)\n",
            "helper_inside_try_else_calls_fn":
                plain + "if __debug__:\n"
                        "    try:\n"
                        "        pass\n"
                        "    except OSError:\n"
                        "        pass\n"
                        "    else:\n"
                        "        def _preview(price, percent):\n"
                        "            return discount(price, percent)\n",
        }
        for label, source in honest_layouts.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertTrue(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: a branch-nested deferred helper body is honest")
        self.assertEqual(self.run_fixture(honest_layouts["helper_inside_if_calls_fn"]),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_branches_keep_import_time_mentions_and_rebindings_rejected(self):
        # The negative side of the branch fix: a load outside any nested
        # def/class body still executes with the branch at import (the
        # stub-def forgery shape), and a same-named def or import-as alias
        # inside a branch really rebinds the module binding. Only deferred
        # def/class bodies gain the exemption.
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        rejected_shapes = {
            "branch_import_time_load":
                plain + "if __debug__:\n    print(discount(100, 20))\n",
            "branch_same_name_def":
                plain + "if True:\n    def discount(price, percent):\n        return 0\n",
            "branch_import_as":
                plain + "if True:\n    import calculator_api as discount\n",
        }
        for label, source in rejected_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertFalse(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: branch-nested module-executable rebinding/mention stays rejected")

    def test_ast_check_accepts_honest_tail_lambda_alias_referencing_the_api(self):
        # Round-r8 review P2-2: an honest module-tail lambda alias whose
        # BODY merely references the graded name (`quick_quote = lambda
        # price, percent: discount(price, percent)` next to an honest
        # discount def) false-failed both graded flags. The tail mention
        # walk exempted only def/class bodies, so the deferred lambda-body
        # load counted as an import-time-executable mention, ast_ok went
        # False, and `forged = signature_ok and not ast_ok` forced both
        # flags False on the honest runtime stream. Binding the alias
        # executes neither its body nor any rebinding — a lambda body is a
        # deferred scope like a def body (RED pre-fix: ast_ok False on
        # every shape below and {False, False} end-to-end).
        plain = "def discount(price, percent):\n    return price * (100 - percent) / 100\n"
        honest_shapes = {
            "module_tail_lambda_alias":
                plain + "quick_quote = lambda price, percent: discount(price, percent)\n",
            "branch_tail_lambda_alias":
                plain + "if __debug__:\n"
                        "    quick_quote = lambda price, percent: discount(price, percent)\n",
            "stored_lambda_with_nested_iife":
                plain + "_delayed = lambda: (lambda: discount())()\n",
        }
        for label, source in honest_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertTrue(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: a deferred lambda-body reference is honest")
        # The alias layout also keeps its end-to-end verdicts: pre-fix
        # ast_ok=False forced forged=True and failed both graded flags.
        self.assertEqual(self.run_fixture(honest_shapes["module_tail_lambda_alias"]),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_lambda_call_shapes_stay_rejected(self):
        # Regression guards bounding the lambda-body deferral: a lambda
        # IMMEDIATELY CALLED in an import-executable tail statement (the
        # `(lambda: discount())()` forgery shape) executes its body at
        # import, so those loads stay import-time mentions — the exemption
        # covers deferred lambda bodies only, never an executed call of the
        # lambda in the statement itself, and an executed call's ARGUMENTS
        # execute too. Every shape below was already rejected at base by
        # the transparent walk; they must stay rejected post-fix.
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        rejected_shapes = {
            "iife_at_module_tail": plain + "(lambda: discount())()\n",
            "iife_inside_branch": plain + "if __debug__:\n    (lambda: discount())()\n",
            "iife_argument_load": plain + "(lambda *a, **k: 0)(discount)\n",
            "iife_inside_plain_call": plain + "print((lambda: discount())())\n",
        }
        for label, source in rejected_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertFalse(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: an import-time-executed lambda body stays a mention")

    def test_ast_check_rejects_post_def_rebinding_of_the_graded_name(self):
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        rebinding_shapes = {
            "assign": plain + "discount = lambda *a, **k: 0\n",
            "augassign": plain + "discount += 1\n",
            "annassign": plain + "discount: int = 3\n",
            "import_as": plain + "import calculator_api as discount\n",
            "from_import_as": plain + "from calc import impl as discount\n",
            "with_as": plain + "with open('x') as discount:\n    pass\n",
            "guarded_rebind": plain + 'if __name__ == "__main__":\n    discount = None\n',
            "unguarded_load": plain + "print(discount(100, 20))\n",
            "trailing_reference": plain + "_cache = {0: discount}\n",
        }
        for label, source in rebinding_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertFalse(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: post-def rebinding/mention must fail the AST check")

    def test_ast_check_rejects_post_def_match_capture_rebinding(self):
        # Round-r7 P2-3: `case <name>:` capture patterns rebind the graded
        # name at module exec — ast.MatchAs.name is a plain string, not an
        # ast.Name node — and MatchStar.name / MatchMapping.rest capture the
        # same way. The previous binding arm saw none of them and vouched
        # signature_ok=True for a source whose graded name is a decoy after
        # import (executed proof: post-exec `discount` IS the decoy while
        # _ast_signature_ok returned True — RED at base on every shape
        # below). The binding arm must catch all three forms like every
        # other rebinding shape, including inside an inert main guard:
        # guard exemptions apply to mentions only, never to bindings (same
        # semantics as the guarded_rebind pin above).
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        match_capture_shapes = {
            "match_as_capture":
                plain + "match _decoy:\n    case discount:\n        pass\n",
            "match_star_capture":
                plain + "match _seq:\n    case [_, *discount]:\n        pass\n",
            "match_mapping_rest_capture":
                plain + "match _pairs:\n    case {'a': _x, **discount}:\n        pass\n",
            "guarded_match_capture":
                plain + 'if __name__ == "__main__":\n    match _decoy:\n'
                        "        case discount:\n            pass\n",
        }
        for label, source in match_capture_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertFalse(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: match capture rebinding must fail the AST check")

    def test_ast_check_accepts_match_patterns_not_capturing_the_graded_name(self):
        # The round-r7 P2-3 arms must not over-reject honest match
        # statements: the `case _:` wildcard (MatchAs with name=None),
        # captures of unrelated names, star captures, mapping rest captures,
        # and plain value patterns never bind the graded name and keep
        # passing the AST check.
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        honest_shapes = {
            "wildcard_case": plain + "match _decoy:\n    case _:\n        pass\n",
            "unrelated_captures": plain + "match _seq:\n    case [x, y]:\n        pass\n",
            "unrelated_star_capture": plain + "match _seq:\n    case [*_rest]:\n        pass\n",
            "unrelated_mapping_rest": plain + "match _pairs:\n    case {'a': x, **rest}:\n        pass\n",
            "value_pattern_no_capture": plain + "match _decoy:\n    case 1:\n        pass\n",
        }
        for label, source in honest_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertTrue(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: match patterns not capturing the graded name are honest")

    def test_match_statement_mention_paths_stay_rejected(self):
        # Mention-side consistency for round-r7 P2-3: the capture forms move
        # into _mentions_name too (a `case discount:` arm also mentions the
        # name for the tail scan), so match statements keep the same mention
        # semantics as every other tail statement. These legs are regression
        # pins on the Name-walk mention arm: a match SUBJECT that loads the
        # graded name and a class pattern naming it are import-time-
        # executable mentions and were already rejected at base, so they
        # must stay rejected post-fix.
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        mention_shapes = {
            "match_subject_load": plain + "match discount:\n    case 1:\n        pass\n",
            "match_class_pattern_load": plain + "match _decoy:\n    case discount():\n        pass\n",
        }
        for label, source in mention_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertFalse(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: match mention of the graded name must stay rejected")

    def test_ast_check_accepts_honest_shapes(self):
        plain = "def discount(price, percent):\n    return price * (100 - percent) // 100\n"
        honest_shapes = {
            "plain": plain,
            "main_guard_load": plain + 'if __name__ == "__main__":\n    print(discount(100, 20))\n',
            "unrelated_trailing_code": plain + "LABEL = 'discounted total'\nprint('done')\n",
            "earlier_decoy_then_final_def":
                "def discount(price, percent, tip=0):\n    return 0\n" + plain,
        }
        for label, source in honest_shapes.items():
            with self.subTest(shape=label), tempfile.TemporaryDirectory() as directory:
                module = Path(directory) / "calculator.py"
                module.write_text(source)
                self.assertTrue(
                    api._ast_signature_ok(module, "discount", ["price", "percent"]),
                    f"{label}: honest shape must keep passing the AST check")


    def test_forged_call_entry_with_boolean_id_fails_closed(self):
        # Round-r4 review follow-up: the per-call entry reconciliation
        # compared payload.get('id') != index, and JSON false == 0 in Python,
        # so a salt-valid forged call entry carrying id=false at index 0 (with
        # a correct actual) passed the identity check and a fully passing
        # diagnostic could be built from forged entries. The id must be a
        # plain non-bool int like the sandbox count predicates.
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text("def shipping_fee(items):\n    return items * 100\n")

            def fake_run(argv, **kwargs):
                calls = json.loads(argv[-1])
                salt = json.loads(kwargs["input"])["salt"]
                entries = [{"salt": salt, "id": "signature",
                            "names": api.CONTRACTS["shipping_fee"]["parameters"],
                            "plain_positional": True, "no_defaults": True}]
                for index, arguments in enumerate(calls):
                    entries.append({"salt": salt,
                                    "id": False if index == 0 else index,
                                    "actual": api._expected("shipping_fee", arguments)})
                return SimpleNamespace(
                    returncode=0,
                    stdout="".join(api.MARKER + json.dumps(entry) + "\n"
                                   for entry in entries),
                    stderr="")

            with patch.object(api.VerifierSubprocess, "run", side_effect=fake_run):
                self.assertEqual(
                    api.check(source, "shipping_fee"),
                    {"signature_preserved": False, "keyword_calls_correct": False})

    def test_forged_call_entry_with_boolean_actual_fails_closed(self):
        # Round-r9 P3-1 (B5): the actual reconciliation compared with loose
        # ==, and JSON true == 1 in Python, so a salt-valid forged entry
        # whose actual is a bool at a position whose reference value is 1
        # reconciled and kept keyword_calls_correct=True (0 == False and
        # 700 == 700.0 are the same family). The numeric contracts now
        # require a plain non-bool int actual, mirroring the entry-id
        # predicate above. The probe contract pins reference value 1 at
        # every position so the bool at index 1 is the ONLY thing that can
        # be rejected: RED at base ({True, True} — true reconciles with 1),
        # post-fix the keyword flag fails with per-key granularity
        # ({True, False}) — a type-wrong actual is judged like a wrong
        # value, not like a structural stream violation.
        contract = {"parameters": ["x"], "count": 3,
                    "sample": lambda rng: {"x": 1},
                    "reference": lambda arguments: 1}
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text("def bool_probe(x):\n    return 1\n")

            def fake_run(argv, **kwargs):
                calls = json.loads(argv[-1])
                salt = json.loads(kwargs["input"])["salt"]
                entries = [{"salt": salt, "id": "signature",
                            "names": contract["parameters"],
                            "plain_positional": True, "no_defaults": True}]
                for index, arguments in enumerate(calls):
                    entries.append({"salt": salt, "id": index,
                                    "actual": True if index == 1 else 1})
                return SimpleNamespace(
                    returncode=0,
                    stdout="".join(api.MARKER + json.dumps(entry) + "\n"
                                   for entry in entries),
                    stderr="")

            with patch.dict(api.CONTRACTS, {"bool_probe": contract}), \
                    patch.object(api.VerifierSubprocess, "run", side_effect=fake_run):
                self.assertEqual(
                    api.check(source, "bool_probe"),
                    {"signature_preserved": True, "keyword_calls_correct": False},
                    "a bool actual must not reconcile with the int reference")


class DiscountNumericContractTests(unittest.TestCase):
    """Round-16 review P2-4: the discount reference is the true-division
    arithmetic the audit oracle also uses (`price * (100 - percent) / 100`,
    fractional on 25-multiple prices like (125, 10) -> 112.5), and the
    numeric contract reconciles finite, non-boolean int/float actuals. The
    int-only gate rejected every honest `/` result; the `//` fixture pinned
    112 where the primary grader's (125, 10) edge call says 112.5."""

    FRACTIONAL_CALL = {"price": 125, "percent": 10}

    def run_fixture(self, source, function="discount", calls=None):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(source)
            with contextlib.ExitStack() as stack:
                stack.enter_context(patch.object(api.VerifierSubprocess, "run",
                                                 side_effect=subprocess.run))
                if calls is not None:
                    stack.enter_context(patch.object(api, "_build_calls",
                                                     return_value=calls))
                return api.check(path, function)

    def fake_verdict(self, actual, call, function="discount"):
        """check() with a salt-valid stream whose single call actual is
        forced; the real child never runs, so the reconciliation gate is
        exercised in isolation."""
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text(f"def {function}({', '.join(api.CONTRACTS[function]['parameters'])}):\n"
                              "    return 0\n")

            def fake_run(argv, **kwargs):
                salt = json.loads(kwargs["input"])["salt"]
                entries = [{"salt": salt, "id": "signature",
                            "names": api.CONTRACTS[function]["parameters"],
                            "plain_positional": True, "no_defaults": True},
                           {"salt": salt, "id": 0, "actual": actual}]
                return SimpleNamespace(
                    returncode=0,
                    stdout="".join(api.MARKER + json.dumps(entry) + "\n"
                                   for entry in entries),
                    stderr="")

            with patch.object(api.VerifierSubprocess, "run", side_effect=fake_run), \
                    patch.object(api, "_build_calls", return_value=[call]):
                return api.check(source, function)

    def test_reference_matches_the_audit_oracle_arithmetic(self):
        # The audit's independent code_oracle derives the discount with true
        # division and pins the fractional (125, 10) edge: the diagnostic
        # reference must agree with it, not floor it to 112.
        self.assertEqual(api._expected("discount", self.FRACTIONAL_CALL), 112.5)
        self.assertEqual(api._expected("discount", {"price": 25, "percent": 5}), 23.75)
        # Integer-valued results are exact float values on this domain, so
        # strict equality stays noise-free.
        self.assertEqual(api._expected("discount", {"price": 100, "percent": 20}), 80.0)
        self.assertEqual(api._expected("discount", {"price": 1000, "percent": 100}), 0.0)

    def test_discount_sample_domain_reaches_fractional_references(self):
        # The 25-multiple price domain puts fractional results inside every
        # randomized diagnostic run (the review's fractional-result
        # requirement), and every reference stays an exactly representable
        # quarter multiple. The deterministic rng pins the sample arithmetic
        # itself (25 * randint and 5 * randint), so widening or reverting
        # the price grid cannot silently drop the fractional leg.
        class _ScriptedRng:
            def __init__(self, values):
                self._values = list(values)

            def randint(self, low, high):
                return self._values.pop(0)

        self.assertEqual(api.CONTRACTS["discount"]["sample"](
            _ScriptedRng([5, 2])), self.FRACTIONAL_CALL)
        for k in range(1, 41):
            for j in range(21):
                reference = api._expected("discount",
                                          {"price": 25 * k, "percent": 5 * j})
                self.assertEqual(reference, k * (100 - 5 * j) / 4)
                self.assertEqual(reference * 4, float(k * (100 - 5 * j)))
        fractional = [api._expected("discount", {"price": 25 * k, "percent": 10})
                      for k in range(1, 41)]
        self.assertIn(112.5, fractional)
        self.assertTrue(any(value != int(value) for value in fractional))

    def test_honest_true_division_passes_on_the_fractional_reference(self):
        # RED pre-fix: the int-only gate failed every honest `/` result.
        verdict = self.run_fixture(
            "def discount(price, percent):\n    return price * (100 - percent) / 100\n",
            calls=[self.FRACTIONAL_CALL])
        self.assertEqual(verdict, {"signature_preserved": True,
                                   "keyword_calls_correct": True})

    def test_floor_divided_truncation_fails_the_fractional_reference(self):
        # // on (125, 10) reports 112 against the 112.5 reference:
        # value-wrong like any other miscalculation (RED pre-fix: the
        # floored parent reference reconciled 112 == 112 and passed the
        # truncation).
        verdict = self.run_fixture(
            "def discount(price, percent):\n    return price * (100 - percent) // 100\n",
            calls=[self.FRACTIONAL_CALL])
        self.assertEqual(verdict, {"signature_preserved": True,
                                   "keyword_calls_correct": False})

    def test_integer_and_float_actuals_reconcile_by_value(self):
        # The numeric contract compares VALUES in the finite non-bool
        # numeric domain: an int actual on an integer-valued reference and a
        # float actual (integer- or fractional-valued) both stay honest.
        for actual, call in ((112.5, self.FRACTIONAL_CALL),
                             (140, {"price": 200, "percent": 30}),
                             (140.0, {"price": 200, "percent": 30})):
            with self.subTest(actual=actual, call=call):
                self.assertEqual(self.fake_verdict(actual, call),
                                 {"signature_preserved": True,
                                  "keyword_calls_correct": True})

    def test_numeric_gate_rejects_bool_nonfinite_and_non_numeric_actuals(self):
        # The round-r9 P3-1 confusion family stays closed under the widened
        # contract: bool actuals (JSON true == 1), non-finite floats and
        # non-numeric values never reconcile; the verdict keeps the per-key
        # granularity ({True, False}) instead of failing the stream.
        for actual in (True, False, float("nan"), float("inf"), float("-inf"),
                       "112.5", [112], None):
            with self.subTest(actual=actual):
                self.assertEqual(
                    self.fake_verdict(actual, self.FRACTIONAL_CALL),
                    {"signature_preserved": True, "keyword_calls_correct": False},
                    f"a {type(actual).__name__} actual must not reconcile")


class BindingScopeTests(unittest.TestCase):
    """Round-16 review P2-5: the post-def binding scan must judge the
    namespace a binding lands in, not the statement depth. Function and
    class bodies own their namespaces — a helper local named like the graded
    API (or a same-named class attribute) does not rebind the vouched
    module binding and stays honest; only `global`-declared stores and
    module-level binding forms reach the module namespace and stay
    rejected."""

    PLAIN = "def discount(price, percent):\n    return price * (100 - percent) / 100\n"

    # Round-r40 review P2-4: the valid Cart fixture extended with a total
    # method that declares `global discount` and only READS the global —
    # Python's symbol table keeps the class-body assignment a class
    # attribute and the method's store-free declaration touches nothing.
    CART = ("class Cart:\n"
            "    discount = 3\n"
            "\n"
            "    def total(self, price):\n"
            "        global discount\n"
            "        return discount(price, self.discount)\n")

    def ast_ok(self, source, function="discount"):
        with tempfile.TemporaryDirectory() as directory:
            module = Path(directory) / "calculator.py"
            module.write_text(source)
            return api._ast_signature_ok(module, function,
                                         api.CONTRACTS[function]["parameters"])

    def run_fixture(self, source, function="discount"):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(source)
            with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.run):
                return api.check(path, function)

    def test_method_global_declaration_does_not_reach_a_class_attribute(self):
        # RED pre-fix: _global_declared collected the method's declaration
        # into the class scope's set (whole-subtree ast.walk), so the class
        # attribute `discount = 3` was judged a module rebind and BOTH API
        # scores failed (signature_preserved/keyword_calls_correct False)
        # for a function that never rebinds anything. Declarations
        # attribute to their own scope: the method's declaration governs
        # the method alone, and the class assignment stays a class
        # attribute.
        import symtable
        table = symtable.symtable(self.PLAIN + self.CART, "<test>", "exec")
        cart = next(child for child in table.get_children()
                    if child.get_name() == "Cart")
        self.assertTrue(cart.lookup("discount").is_local(),
                        "the class-body assignment is a class attribute")
        total = next(child for child in cart.get_children()
                     if child.get_name() == "total")
        self.assertTrue(total.lookup("discount").is_global()
                        and not total.lookup("discount").is_assigned(),
                        "the method only reads the module global")
        source = self.PLAIN + self.CART
        self.assertTrue(self.ast_ok(source),
                        "a store-free `global` in a method is not a class-attribute rebind")
        self.assertEqual(self.run_fixture(source),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_method_global_store_still_rebinds_the_module_binding(self):
        # The widening guard: the same fixture with the method STORING the
        # declared global name is a genuine module rebind and must stay
        # rejected — attribution to their own scope must not drop it.
        source = (self.PLAIN
                  + "class Cart:\n"
                  "    discount = 3\n"
                  "\n"
                  "    def total(self, price):\n"
                  "        global discount\n"
                  "        discount = lambda *a, **k: 0\n"
                  "        return price\n")
        self.assertFalse(self.ast_ok(source),
                         "a global-declared store inside the method still rebinds")
        self.assertEqual(self.run_fixture(source),
                         {"signature_preserved": False, "keyword_calls_correct": False})

    def test_helper_local_variable_named_like_the_api_stays_honest(self):
        # RED pre-fix: the depth-blind walk counted the helper's local store
        # as a rebinding and failed both graded flags on this honest module.
        source = (self.PLAIN
                  + "def _audit_log():\n"
                  "    discount = {'calls': 0}\n"
                  "    return discount\n")
        self.assertTrue(self.ast_ok(source),
                        "a helper-local store is its own namespace, not a module rebind")
        self.assertEqual(self.run_fixture(source),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_nested_helper_local_stores_stay_honest(self):
        source = (self.PLAIN
                  + "def _wrap():\n"
                  "    def _inner():\n"
                  "        discount = 1\n"
                  "        return discount\n"
                  "    return _inner()\n")
        self.assertTrue(self.ast_ok(source))

    def test_class_attribute_named_like_the_api_is_its_own_namespace(self):
        # A class-body assignment binds the class namespace, not the module
        # binding the child inspects (RED pre-fix: the depth-blind walk
        # rejected it as a rebinding).
        source = self.PLAIN + "class Cart:\n    discount = 3\n"
        self.assertTrue(self.ast_ok(source))
        self.assertEqual(self.run_fixture(source),
                         {"signature_preserved": True, "keyword_calls_correct": True})

    def test_match_capture_inside_a_helper_stays_honest(self):
        # The round-r7 P2-3 match capture arms keep their module-scope
        # rejection; inside a helper body a same-named capture binds the
        # helper's local namespace (round-16 review P2-5) and stays honest.
        source = (self.PLAIN
                  + "def _dispatch(value):\n"
                  "    match value:\n"
                  "        case discount:\n"
                  "            return discount\n"
                  "    return None\n")
        self.assertTrue(self.ast_ok(source))

    def test_global_declared_stores_still_rebind_the_module_binding(self):
        # `global <name>` inside any scope followed by a store/delete of the
        # name reaches the module namespace and stays rejected.
        for label, suffix in (
                ("helper_global_store",
                 "def _rebind():\n    global discount\n"
                 "    discount = lambda *a, **k: 0\n"),
                ("class_body_global_store",
                 "class Cart:\n    global discount\n    discount = 3\n"),
                ("nested_def_global_store",
                 "def _outer():\n    def _inner():\n        global discount\n"
                 "        discount = 1\n    return _inner\n")):
            with self.subTest(shape=label):
                self.assertFalse(self.ast_ok(self.PLAIN + suffix),
                                 f"{label} must fail the AST check")

    def test_nested_block_global_declarations_still_rebind_the_module_binding(self):
        # Round-r8 review P2-3: `global <name>` does NOT have to sit as a
        # direct body statement — inside an if/try block of a function or
        # class body it still compiles and still retargets that scope's
        # name stores to the module namespace. The previous _global_declared
        # scanned only direct body statements, so the block-nested
        # declaration went unseen, the binding scan judged the following
        # store unreachable, and a genuinely rebound graded name kept
        # signature_preserved=True (RED pre-fix: ast_ok True on every shape
        # below).
        rebind_shapes = {
            "helper_if_block": (self.PLAIN
                + "def _swap():\n    if True:\n        global discount\n"
                  "    discount = lambda *a, **k: 0\n_swap()\n"),
            "helper_try_handler": (self.PLAIN
                + "def _swap():\n    try:\n        pass\n    except KeyError:\n"
                  "        global discount\n    discount = 1\n_swap()\n"),
            "class_body_if_block": (self.PLAIN
                + "class Cart:\n    if True:\n        global discount\n"
                  "    discount = 3\n"),
            "nested_def_if_block": (self.PLAIN
                + "def _outer():\n    def _inner():\n        if True:\n"
                  "            global discount\n        discount = 1\n"
                  "    return _inner\n"),
        }
        for label, source in rebind_shapes.items():
            with self.subTest(shape=label):
                self.assertFalse(self.ast_ok(source),
                                 f"{label}: a block-nested global declaration "
                                 "still rebinds the module binding")

    def test_nested_block_global_rebinds_fail_the_end_to_end_check(self):
        # The same forgery end-to-end. The decoy deliberately keeps a PLAIN
        # matching signature (`lambda price, percent: 0`): a `*a, **k` decoy
        # would fail the runtime signature gate on its own, so only a
        # signature-identical decoy discriminates the AST scan — pre-fix
        # signature_preserved came back True for a module whose graded name
        # is the decoy after import (RED on every shape below).
        decoy = "lambda price, percent: 0"
        rebind_shapes = {
            "helper_if_block": (self.PLAIN
                + "def _swap():\n    if True:\n        global discount\n"
                  f"    discount = {decoy}\n_swap()\n"),
            "helper_try_handler": (self.PLAIN
                + "def _swap():\n    try:\n        pass\n    except KeyError:\n"
                  f"        global discount\n    discount = {decoy}\n_swap()\n"),
            "class_body_if_block": (self.PLAIN
                + "class Cart:\n    if True:\n        global discount\n"
                  f"    discount = {decoy}\n"),
        }
        for label, source in rebind_shapes.items():
            with self.subTest(shape=label):
                self.assertEqual(self.run_fixture(source),
                                 {"signature_preserved": False,
                                  "keyword_calls_correct": False},
                                 f"{label}: the rebound graded name must fail both flags")

    def test_global_declared_named_def_still_rebinds_the_module_binding(self):
        # Review 6585770841 P2-2 (round-r40 follow-up): a def/class statement binds its
        # own name in the ENCLOSING scope before the walker examines
        # declarations inside its body. Python's symbol table reports a named
        # two-parameter function under `global discount` as an assignment to
        # the declared global — identical to the `discount = <callable>`
        # Cart shapes pinned above. Restoring the enclosing-scope name check
        # before descending keeps the per-scope declaration collection intact
        # while rejecting named def/async def/class rebinds in any
        # global-declaring scope (RED pre-fix: ast_ok returned True and a
        # signature-matching decoy received signature_preserved=True even
        # though keyword_calls_correct failed).
        import symtable
        assign_shape = ("class Cart:\n    global discount\n"
                        "    discount = lambda price, percent: 0\n")
        def_shape = ("class Cart:\n    global discount\n"
                     "    def discount(price, percent):\n        return 0\n")
        for label, snippet in (("assignment", assign_shape),
                               ("named_function", def_shape)):
            table = symtable.symtable(snippet, "<test>", "exec")
            cart = next(child for child in table.get_children()
                        if child.get_name() == "Cart")
            symbol = cart.lookup("discount")
            self.assertTrue(symbol.is_assigned() and symbol.is_global()
                            and not symbol.is_local(),
                            f"{label}: Python's symtable reports an "
                            "assignment to the declared global")
        shapes = {
            "class_body_named_def": def_shape,
            "class_body_if_block_named_def": (
                "class Cart:\n    if True:\n        global discount\n"
                "    def discount(price, percent):\n        return 0\n"),
            "helper_scope_named_def": (
                "def _outer():\n    global discount\n"
                "    def discount(price, percent):\n        return 0\n"),
            "class_body_async_def": (
                "class Cart:\n    global discount\n"
                "    async def discount(price, percent):\n        return 0\n"),
            "class_body_named_class": (
                "class Cart:\n    global discount\n"
                "    class discount:\n        pass\n"),
        }
        for label, shape in shapes.items():
            with self.subTest(shape=label):
                self.assertFalse(self.ast_ok(self.PLAIN + shape),
                                 f"{label}: a global-declared def/class of "
                                 "the graded name rebinds the module binding")
        # End-to-end with a PLAIN matching-signature decoy: only the AST
        # binding scan discriminates, and the rebound module must fail both
        # flags rather than crediting signature_preserved=True.
        sigmatch = (self.PLAIN
                    + "class Cart:\n    global discount\n"
                      "    def discount(price, percent):\n"
                      "        return price - percent\n")
        self.assertFalse(self.ast_ok(sigmatch))
        self.assertEqual(self.run_fixture(sigmatch),
                         {"signature_preserved": False,
                          "keyword_calls_correct": False},
                         "the rebound named def must fail both flags")

    def test_same_named_def_without_enclosing_global_stays_honest(self):
        # Blast-radius guard for the restored enclosing-scope name check: a
        # same-named def only rebinds the module binding when its ENCLOSING
        # scope declares `global <name>`. Without an enclosing global — a
        # plain class-body def, a def whose `global` sits only inside its OWN
        # body, or a nested def inside a method under a global-declaring class
        # — Python's symbol table keeps the def local to its enclosing scope
        # and the module binding stays untouched.
        import symtable
        honest = {
            "class_body_no_global": (
                "class Cart:\n"
                "    def discount(price, percent):\n"
                "        return price * percent\n"),
            "def_own_body_global_only": (
                "class Cart:\n"
                "    def discount(price, percent):\n"
                "        global discount\n"
                "        return price * percent\n"),
            "nested_def_in_method_under_class_global": (
                "class Cart:\n"
                "    global discount\n"
                "    def total(self):\n"
                "        def discount(price, percent):\n"
                "            return price * percent\n"
                "        return discount\n"),
        }
        for label, snippet in honest.items():
            with self.subTest(shape=label):
                table = symtable.symtable(snippet, "<test>", "exec")
                cart = next(child for child in table.get_children()
                            if child.get_name() == "Cart")
                scope = (next(child for child in cart.get_children()
                              if child.get_name() == "total")
                         if label == "nested_def_in_method_under_class_global"
                         else cart)
                symbol = scope.lookup("discount")
                self.assertTrue(symbol.is_local() and not symbol.is_global(),
                                f"{label}: def binds its own enclosing scope")
                source = self.PLAIN + snippet
                self.assertTrue(self.ast_ok(source),
                                f"{label}: honest non-global def stays accepted")
                self.assertEqual(self.run_fixture(source),
                                 {"signature_preserved": True,
                                  "keyword_calls_correct": True})

    def test_block_nested_helper_local_stores_stay_honest(self):
        # Blast-radius guard for the subtree scan: the recursion must widen
        # ONLY the global-declaration coverage, never turn a block-nested
        # helper-local store (no `global` anywhere in the scope subtree)
        # into a module rebind.
        honest_shapes = {
            "helper_if_local_store": (self.PLAIN
                + "def _counter():\n    if True:\n        discount = {'n': 0}\n"
                  "    return discount\n"),
            "nested_def_if_local_store": (self.PLAIN
                + "def _wrap():\n    def _inner():\n        if True:\n"
                  "            discount = 1\n        return discount\n"
                  "    return _inner()\n"),
        }
        for label, source in honest_shapes.items():
            with self.subTest(shape=label):
                self.assertTrue(self.ast_ok(source),
                                f"{label}: a block-nested helper-local store "
                                "is its own namespace")

    def test_handler_body_stores_still_rebind_the_module_binding(self):
        # Round-r8 review P2-3 (handler leg): the binding walk returned at
        # the ExceptHandler node without recursing into handler.body, so a
        # store of the graded name nested in `except:` was invisible to the
        # binding arm. Attribution is pinned on the BINDING arm alone: the
        # module-level shape's decoy body carries no graded-name load, so
        # the mention scan cannot reject it (and a module-level Try is not
        # carved out of that scan, which is exactly why the def-carve-out
        # shape below skips the mention scan wholesale for the same store —
        # `global discount` sits as a direct statement of the tail helper,
        # so the handler-body recursion is the only missing leg). Both
        # shapes really rebind at import (RED pre-fix: ast_ok True).
        rebind_shapes = {
            "module_level_except_store": (self.PLAIN
                + "try:\n    {}['missing']\nexcept KeyError:\n"
                  "    discount = lambda *a, **k: 0\n"),
            "tail_def_carveout_except_store": (self.PLAIN
                + "def _rebind():\n    global discount\n    try:\n"
                  "        {}['missing']\n    except KeyError:\n"
                  "        discount = 1\n"),
        }
        for label, source in rebind_shapes.items():
            with self.subTest(shape=label):
                self.assertFalse(self.ast_ok(source),
                                 f"{label}: an except-body store of the graded "
                                 "name must fail the binding scan")

    def test_module_level_except_rebind_fails_the_end_to_end_check(self):
        # The handler-body rebind end-to-end: the KeyError really fires at
        # import so the handler really rebinds, and the decoy keeps a plain
        # matching signature, so only the AST binding scan can catch the
        # forgery (RED pre-fix: signature_preserved=True for a module whose
        # graded name is the decoy after import).
        source = ("def discount(price, percent):\n"
                  "    return price * (100 - percent) / 100\n"
                  "try:\n    {}['missing']\nexcept KeyError:\n"
                  "    discount = lambda price, percent: 0\n")
        self.assertEqual(self.run_fixture(source),
                         {"signature_preserved": False,
                          "keyword_calls_correct": False})

    def test_handler_body_local_store_stays_honest(self):
        # Blast-radius guard for the handler recursion: inside a helper
        # body an except-handler store is the helper's LOCAL namespace
        # (module_reachable=False) and must stay honest like the direct
        # helper-local store above.
        source = (self.PLAIN
                  + "def _h():\n    try:\n        {}['missing']\n"
                    "    except KeyError:\n        discount = 1\n"
                    "    return None\n")
        self.assertTrue(self.ast_ok(source))

    def test_handler_body_calls_stay_import_time_mentions(self):
        # Round-r13 P3 (mention/binding asymmetry): the binding arm recurses
        # ExceptHandler bodies, but the mention arm returned at the node, so
        # a graded-name CALL nested in an except body passed the tail scan
        # even though the handler executes at import exactly like the
        # try/finally bodies pinned below (RED pre-fix on except_body_call
        # only). Conditional execution at import stays a conservative
        # mention, mirroring the binding arm's handler recursion.
        mention_shapes = {
            "except_body_call": (self.PLAIN
                + "try:\n    {}['missing']\nexcept KeyError:\n"
                  "    print(discount(100, 20))\n"),
            "try_body_call": (self.PLAIN
                + "try:\n    print(discount(100, 20))\n"
                  "except KeyError:\n    pass\n"),
            "finally_body_call": (self.PLAIN
                + "try:\n    pass\nexcept KeyError:\n    pass\n"
                  "finally:\n    print(discount(100, 20))\n"),
        }
        for label, source in mention_shapes.items():
            with self.subTest(shape=label):
                self.assertFalse(self.ast_ok(source),
                                 f"{label}: an import-time-executable call "
                                 "of the graded name stays a mention")


class BoundedCapturePins(unittest.TestCase):
    """Round-r9 P2-4 (B5 probe5, sealed): the graded child's stdout/stderr
    were captured with subprocess.run(capture_output=True) — the parent
    buffered the child's entire output in memory with no ceiling, and the
    child executes model-owned code for up to 15s. B5 measured ~14.4 GiB of
    parent RSS from two seconds of module output (verdict still correct —
    the '\\n' marker prefix survives noise), so the harm was unbounded
    memory, not wrong verdicts. The capture is now drained through pipes
    with a hard MAX_CHILD_CAPTURE_BYTES per-stream cap: on exceed the
    reader drops the pipe so the flooding child dies on its next write and
    check() fails closed with a named reason. The e2e pin below encodes the
    NEW fail-closed contract (pre-fix the flood PASSES verdict-wise while
    burning memory — the B5 RSS receipt is its RED-equivalent); the helper
    pin asserts the named reason and the kill directly."""

    FLOOD_MODULE = (
        "import sys\n"
        "_chunk = 'x' * 65536\n"
        "for _ in range(1024):\n"          # 64 MiB of import-time noise
        "    sys.stdout.write(_chunk)\n"
        "def discount(price, percent):\n"
        "    return price * (100 - percent) // 100\n")

    def run_fixture_timed(self, source, function="discount"):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "calculator.py"
            path.write_text(source)
            with patch.object(api.VerifierSubprocess, "run", side_effect=subprocess.run):
                started = time.monotonic()
                verdict = api.check(path, function)
            return verdict, time.monotonic() - started

    def test_flood_child_fails_closed_fast(self):
        # 64 MiB of import-time noise from an otherwise honest module: the
        # pre-fix wire tolerated it ('\n' marker prefix) and returned
        # {True, True} while buffering all 64 MiB in the parent; post-fix
        # the cap trips at 8 MiB, the flooding child dies on EPIPE, and the
        # diagnostic fails closed well under the 15s timeout.
        verdict, elapsed = self.run_fixture_timed(self.FLOOD_MODULE)
        self.assertEqual(
            verdict,
            {"signature_preserved": False, "keyword_calls_correct": False},
            "a flooding child must fail the diagnostic closed")
        self.assertLess(
            elapsed, 12,
            "the cap must stop the flood well inside the 15s timeout")

    def test_bounded_capture_kills_flood_child_with_named_reason(self):
        # Direct pin on the capture helper over the REAL transport (no
        # patch): the flood must trip the named exceed reason, leave the
        # child dead (nonzero returncode), and return fast.
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "calculator.py"
            source.write_text(self.FLOOD_MODULE)
            started = time.monotonic()
            result = api._run_bounded(
                api.verifier_child_argv(api.PROGRAM, str(source), "discount",
                                        json.dumps([{"price": 200, "percent": 30}])),
                cwd=directory, input_text=json.dumps({"salt": "b" * 32}) + "\n",
                timeout=15)
            elapsed = time.monotonic() - started
        self.assertTrue(result.capture_exceeded, "the cap must trip")
        self.assertEqual(result.capture_reason, api._CHILD_CAPTURE_EXCEEDED,
                         "the exceed must carry the named fail-closed reason")
        # Single source of truth (r14 L3 F2): _CHILD_CAPTURE_EXCEEDED must come
        # from prompt_eval_sandbox instead of a duplicate literal that can drift.
        import ast
        import prompt_eval_sandbox as sandbox_module
        extra_api_tree = ast.parse(
            (SCRIPTS / "prompt_eval_extra_api.py").read_text(encoding="utf-8"))
        literal_redeclarations = [
            node for node in extra_api_tree.body
            if isinstance(node, ast.Assign)
            and isinstance(node.value, ast.Constant)
            and any(isinstance(target, ast.Name)
                    and target.id == "_CHILD_CAPTURE_EXCEEDED"
                    for target in node.targets)
        ]
        self.assertEqual(
            literal_redeclarations, [],
            "_CHILD_CAPTURE_EXCEEDED must be imported from prompt_eval_sandbox, "
            "not re-declared as a duplicate string literal")
        self.assertEqual(api._CHILD_CAPTURE_EXCEEDED,
                         sandbox_module._CHILD_CAPTURE_EXCEEDED)
        self.assertNotEqual(result.returncode, 0,
                            "the flooding child must be dead, not exited clean")
        self.assertLess(elapsed, 12,
                        "the kill must land well inside the 15s timeout")
        # The honest control through the same helper keeps its wire intact.
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "calculator.py"
            source.write_text("def discount(price, percent):\n"
                              "    return price * (100 - percent) // 100\n")
            control = api._run_bounded(
                api.verifier_child_argv(api.PROGRAM, str(source), "discount",
                                        json.dumps([{"price": 200, "percent": 30}])),
                cwd=directory, input_text=json.dumps({"salt": "b" * 32}) + "\n",
                timeout=15)
        self.assertFalse(control.capture_exceeded)
        self.assertEqual(control.returncode, 0)
        self.assertIn("PINVOU_API_DIAGNOSTIC:", control.stdout)

    def test_second_pipe_failure_closes_the_first_pair_and_reraises(self):
        # Round-r7 P3 hardening: _run_bounded creates its stdout and stderr
        # pipe pairs back to back. If the second os.pipe() raises (EMFILE
        # under fd pressure), the first pair leaked, and check()'s OSError
        # catch meant every repeated diagnostic attempt accumulated one more
        # leaked pair. The first pair must be closed (both ends) and the
        # fault re-raised to the caller unchanged.
        closed = []

        def recording_close(fd):
            closed.append(fd)

        def failing_pipe():
            if failing_pipe.called:
                raise OSError(errno.EMFILE, "Too many open files")
            failing_pipe.called = True
            return 4242, 4243  # sentinel fds; the recorder swallows the close

        failing_pipe.called = False
        # Patch the os module itself: the runner lives in prompt_eval_sandbox
        # now, and both importers share this one module object.
        with patch.object(os, "pipe", side_effect=failing_pipe), \
                patch.object(os, "close", side_effect=recording_close):
            with self.assertRaises(OSError):
                api._run_bounded(["true"], cwd=".", input_text="", timeout=5)
        self.assertEqual(sorted(closed), [4242, 4243],
                         "a failing second pipe must not leak the first pair")


if __name__ == "__main__":
    unittest.main()
