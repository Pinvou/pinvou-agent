"""Regression tests for post-#1023 review follow-ups (pre-receipt containment, oracle accounting, proxy drain)."""

import contextlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


SCRIPTS = Path(__file__).resolve().parents[1]
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


suite = load_module("followup_suite", "eval-prompt-suite.py")
audit = load_module("followup_audit", "audit-prompt-eval.py")
cases = load_module("followup_community_cases", "prompt_eval_community_cases.py")
retest_cases = load_module("followup_retest_cases", "prompt_eval_retest_cases.py")
repair_cases = load_module("followup_repair_cases", "prompt_eval_repair_cases.py")
extra_api = load_module("followup_extra_api", "prompt_eval_extra_api.py")
extra_alias = load_module("followup_extra_alias", "prompt_eval_extra_alias.py")
sandbox = load_module("followup_sandbox", "prompt_eval_sandbox.py")
proxy_module = load_module("followup_proxy", "prompt_eval_model_proxy.py")


class _FakeRunner:
    def __init__(self, factory):
        self._factory = factory
        self.calls = []

    def run(self, args, **kwargs):
        self.calls.append((args, kwargs))
        return self._factory(args, kwargs)


def _marker_line(payload):
    return "PINVOU_UNITTEST:" + json.dumps(payload) + "\n"


class UnitTestBoundedProtocolNegativeTests(unittest.TestCase):
    def _run_with_summary(self, build_stdout, returncode=0):
        with tempfile.TemporaryDirectory() as directory:
            def factory(_args, kwargs):
                salt = json.loads(kwargs["input"])["salt"]
                base = {"salt": salt, "ran": 2, "failed": 0, "errors": 0}
                return SimpleNamespace(returncode=returncode, stdout=build_stdout(salt, base), stderr="")
            return sandbox.run_unittest_bounded(Path(directory), _FakeRunner(factory), timeout=5)

    def test_negative_marker_matrix_fails_closed(self):
        cases_list = [
            (lambda salt, base: _marker_line({**base, "salt": "0" * 32}), 0, "wrong salt"),
            (lambda salt, base: _marker_line(base), 1, "nonzero returncode with valid marker"),
            (lambda salt, base: _marker_line(base) * 2, 0, "duplicate marker lines"),
            (lambda salt, base: _marker_line({**base, "ran": True}), 0, "boolean ran"),
            (lambda salt, base: _marker_line({**base, "ran": 0}), 0, "zero executed tests"),
            (lambda salt, base: _marker_line({**base, "unexpected_successes": 1}), 0, "unexpected successes"),
            (lambda salt, base: _marker_line({**base, "unexpected_successes": True}), 0, "bool unexpected_successes"),
            (lambda salt, base: _marker_line({**base, "failed": False}), 0, "boolean failed"),
            (lambda salt, base: _marker_line({**base, "errors": False}), 0, "boolean errors"),
            (lambda salt, base: _marker_line({**base, "failed": None, "errors": None}), 0, "null failed/errors"),
            (lambda salt, base: "prefix " + _marker_line(base), 0, "marker glued to non-marker prefix"),
        ]
        for build, rc, label in cases_list:
            with self.subTest(label=label):
                self.assertFalse(self._run_with_summary(build, returncode=rc))

    def test_real_child_skips_and_unexpected_success_accounting(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text("def discount(p, c):\n    return p * c / 100\n")
            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.skip('all skipped')\n"
                "    def test_a(self):\n        self.assertEqual(discount(100, 20), 80)\n")
            self.assertFalse(sandbox.run_unittest_bounded(root, subprocess, timeout=15),
                             "skip-all must not count as genuinely executed tests")

            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.skip('platform skip')\n"
                "    def test_skipped(self):\n        self.fail('never runs')\n"
                "    def test_real(self):\n        self.assertEqual(discount(100, 20), 20)\n")
            # One genuinely executed passing test alongside a skipped test still passes.
            self.assertTrue(sandbox.run_unittest_bounded(root, subprocess, timeout=15))

            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    @unittest.expectedFailure\n"
                "    def test_unexpected_success(self):\n        self.assertEqual(discount(100, 20), 20)\n"
                "    def test_ok(self):\n        self.assertEqual(discount(100, 20), 20)\n")
            self.assertFalse(sandbox.run_unittest_bounded(root, subprocess, timeout=15),
                             "unexpected success must fail like unittest exit code 1")

    def test_unterminated_child_stdout_does_not_corrupt_markers(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text(
                "print('loading calc', end='')\n"
                "def discount(price, percent):\n"
                "    print(f'calc {price}', end='')\n"
                "    return price * (100 - percent) / 100\n")
            (root / "test_calc.py").write_text(
                "import sys, unittest\nfrom calculator import discount\n"
                "print('importing tests', end='')\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n"
                "        sys.stdout.write('in test without newline')\n"
                "        self.assertEqual(discount(100, 20), 80)\n")
            self.assertTrue(sandbox.run_unittest_bounded(root, subprocess, timeout=15))
            self.assertTrue(sandbox.run_randomized_oracle(
                root, subprocess, "calculator", "discount",
                lambda rng: [rng.randint(10, 500), rng.choice([0, 5, 10, 20])],
                lambda args: args[0] * (100 - args[1]) / 100,
                timeout=15, count=4, edge_calls=([100, 20], [50, 0])))

    def test_randomized_oracle_partial_exit_and_wrong_index_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calc.py").write_text(
                "_calls = 0\n"
                "def f(x):\n"
                "    global _calls\n    _calls += 1\n"
                "    if _calls >= 2:\n"
                "        import sys\n        sys.stdout.flush()\n        raise SystemExit(0)\n"
                "    return x * 2\n")
            self.assertFalse(sandbox.run_randomized_oracle(
                root, subprocess, "calc", "f", lambda rng: [1],
                lambda args: args[0] * 2, timeout=10, count=4))

            def wrong_index(args, _kwargs):
                calls = json.loads(args[-1])
                lines = "".join("PINVOU_ORACLE:" + json.dumps({"index": 99, "actual": c[0] * 2}) + "\n"
                                for c in calls)
                return SimpleNamespace(returncode=0, stdout=lines, stderr="")
            self.assertFalse(sandbox.run_randomized_oracle(
                root, _FakeRunner(wrong_index), "calc", "f", lambda rng: [1],
                lambda args: args[0] * 2, timeout=10, count=4))


class GrandchildHeldPipeTimeoutPayloadPins(unittest.TestCase):
    """Round-r13 P3: on TimeoutExpired the direct child is killed, but a
    grandchild that inherited the pipe write ends keeps them open — the
    readers never see EOF, ``thread.join(timeout=5)`` gives up, and the
    re-raised TimeoutExpired attached b"" for that stream while the
    already-drained bytes sat in the still-blocked reader (its read fd and
    daemon thread stay parked until the grandchild exits). The payload must
    carry the bytes drained before the join deadline and note the held
    streams, so the drivers' host-timeout logs show the evidence is
    partial. The normal EOF paths stay byte-identical (pinned in
    test_prompt_eval_r7_sandbox_bounded)."""

    def test_grandchild_held_stderr_payload_keeps_the_drained_bytes(self):
        run = sandbox.bounded_run
        code = ("import subprocess, sys, time\n"
                "sys.stderr.write('PARTIAL GRANDCHILD EVIDENCE\\n')\n"
                "sys.stderr.flush()\n"
                "subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(20)'],\n"
                "                 stdout=subprocess.DEVNULL)\n"
                "time.sleep(20)\n")
        with self.assertRaises(subprocess.TimeoutExpired) as captured:
            run([sys.executable, "-c", code], timeout=1, spawner=subprocess.run)
        error = captured.exception
        self.assertIn(b"PARTIAL GRANDCHILD EVIDENCE", error.stderr,
                      "RED at base: the grandchild holds the stderr write "
                      "end so the reader never sees EOF and the payload "
                      "attaches b\"\" — the bytes drained before the join "
                      "deadline must ride the payload instead")
        self.assertIn(b"grandchild_held_pipe", error.stderr,
                      "the payload must note the evidence is partial "
                      "because a grandchild still holds the write end")
        # The note rides only the held stream: the stdout reader saw EOF
        # (the grandchild's stdout was redirected) and keeps its exact
        # empty payload.
        self.assertEqual(error.stdout, b"")


class OracleSaltProtocolPins(unittest.TestCase):
    """Round-2 P2-4 (1053-F3 F3-1): the randomized-oracle child carried no
    capability secret, so a module that defines no graded callable at all —
    or a fake runner replaying argv — could emit fully correct markers and
    pass parent reconciliation (probe: run_randomized_oracle -> True for a
    module with no `total_fee`/`f` at all). Every run now carries a fresh
    stdin secret the child binds into every marker line; the parent rejects
    markers whose secret differs."""

    @staticmethod
    def _workspace(root):
        (root / "calc.py").write_text("def f(x):\n    return x * 2\n")

    def test_forged_markers_without_the_salt_fail_closed(self):
        def forging_runner(args, _kwargs):
            calls = json.loads(args[-1])
            lines = "".join(
                "PINVOU_ORACLE:" + json.dumps({"index": index, "actual": call[0] * 2}) + "\n"
                for index, call in enumerate(calls))
            return SimpleNamespace(returncode=0, stdout=lines, stderr="")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._workspace(root)
            self.assertFalse(
                sandbox.run_randomized_oracle(
                    root, _FakeRunner(forging_runner), "calc", "f", lambda rng: [1],
                    lambda args: args[0] * 2, timeout=10, count=4),
                "salt-less forged markers must fail reconciliation (RED pre-fix: True)")

    def test_markers_bound_to_a_wrong_secret_fail_closed(self):
        def wrong_salt_runner(args, kwargs):
            calls = json.loads(args[-1])
            lines = "".join(
                "PINVOU_ORACLE:" + json.dumps(
                    {"salt": "0" * 32, "index": index, "actual": call[0] * 2}) + "\n"
                for index, call in enumerate(calls))
            return SimpleNamespace(returncode=0, stdout=lines, stderr="")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._workspace(root)
            self.assertFalse(
                sandbox.run_randomized_oracle(
                    root, _FakeRunner(wrong_salt_runner), "calc", "f", lambda rng: [1],
                    lambda args: args[0] * 2, timeout=10, count=4),
                "markers bound to a foreign secret must fail reconciliation")

    def test_honest_child_binds_the_issued_secret_and_passes(self):
        def echoing_runner(args, kwargs):
            # A runner that transparently forwards stdin proves the honest
            # child reads the issued secret from the input channel and binds
            # it into every marker line.
            result = subprocess.run(args, input=kwargs["input"], cwd=kwargs["cwd"],
                                    capture_output=True, text=True, errors="replace",
                                    timeout=kwargs["timeout"], env=kwargs["env"])
            marker = [line for line in result.stdout.splitlines()
                      if line.startswith("PINVOU_ORACLE:")]
            self.assertTrue(marker)
            for line in marker:
                self.assertEqual(json.loads(line[len("PINVOU_ORACLE:"):])["salt"],
                                 json.loads(kwargs["input"])["salt"],
                                 "the honest child must bind the issued secret")
            return result

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._workspace(root)
            self.assertTrue(
                sandbox.run_randomized_oracle(
                    root, _FakeRunner(echoing_runner), "calc", "f", lambda rng: [1],
                    lambda args: args[0] * 2, timeout=10, count=4),
                "the honest salt-bound child must keep passing")

    def test_import_time_oracle_forgery_fails_closed_through_the_real_child(self):
        # The end-to-end forgery shape: the module computes the public
        # reference from its own argv at import time, prints every marker
        # line and hard-exits — no graded callable involved. Pre-fix this
        # passed on both runners; this forgery is salt-ignorant (it never
        # consumes the stdin secret line), so its marker lines fail the
        # parent's salt gate. That is not a secrecy claim: a same-
        # interpreter forgery CAN read the secret at import time via
        # sys.modules['__main__']._salt or a frame walk — the documented
        # residual trust boundary (run_randomized_oracle docstring), which
        # the salt protocol only raises the bar to, never eliminates.
        # Run through the real plain child spawn; the sandboxed variant is
        # covered by the shadow-import pins.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calc.py").write_text(
                "def f(x):\n    return x * 2\n"
                "import sys\n"
                "_calls = __import__('json').loads(sys.argv[3])\n"
                "_out = []\n"
                "for _i, _c in enumerate(_calls):\n"
                "    _out.append('\\nPINVOU_ORACLE:' + __import__('json').dumps(\n"
                "        {'index': _i, 'actual': _c[0] * 2}))\n"
                "sys.stdout.write(''.join(_out))\n"
                "sys.stdout.flush()\n"
                "raise SystemExit(0)\n")
            self.assertFalse(
                sandbox.run_randomized_oracle(
                    root, subprocess, "calc", "f", lambda rng: [1],
                    lambda args: args[0] * 2, timeout=10, count=4),
                "the import-time forgery must fail closed through the real child")


class MergeOracleResultStripReconcilePins(unittest.TestCase):
    """The merge_oracle result-strip leg (r8 verdict P3 list): an entry that
    carries the honest per-run salt and index but drops the `"result"` key
    entirely must fail parent reconciliation. The production guard is
    prompt_eval_community_cases.merge_oracle's `if "result" not in report:
    return False` — read before any `report["result"]` access, so the
    current honest behavior is fail-closed False at the grade gate (no bare
    KeyError); this pin pins exactly that. Runs through the same real
    verifier-child harness as the sibling MergeOracleReconcileHardeningTests
    (test_prompt_eval_community.py): the honest salt-bound child runs for
    real, then one reconciled entry is rewritten — everything else stays
    honest, so only the guard under test can reject."""

    HONEST_MERGE = ("import copy\n"
                    "def merge_config(a, b):\n"
                    " r=copy.deepcopy(a)\n"
                    " for k,v in b.items():\n"
                    "  r[k]=merge_config(r[k],v) if k in r and isinstance(r[k],dict) "
                    "and isinstance(v,dict) else copy.deepcopy(v)\n"
                    " return r\n")

    def _run_with_mutated_entry(self, path, index, mutate_entry):
        # Same shape as MergeOracleReconcileHardeningTests: run the real
        # verifier child (honest output, salt-bound), then rewrite one
        # reconciled entry in the marker line. `cases.subprocess` is the
        # shared sys.modules singleton, so unrelated runs (e.g. the
        # sandbox's -P capability probe) must pass through untouched.
        honest_run = cases.subprocess.run
        prefix = "PINVOU_MERGE_ORACLE:"

        def run(*args, **kwargs):
            argv = args[0] if args else kwargs.get("args") or []
            is_merge_child = ("-c" in argv
                              and "PINVOU_MERGE_ORACLE" in argv[argv.index("-c") + 1])
            if not is_merge_child:
                return honest_run(*args, **kwargs)
            result = honest_run(*args, **kwargs)
            lines = (result.stdout or "").splitlines()
            marker_lines = [line[len(prefix):] for line in lines
                            if line.startswith(prefix)]
            reports = json.loads(marker_lines[0])
            mutated = mutate_entry(reports[index])
            if mutated is not None:
                reports[index] = mutated
            stdout = "\n".join(
                (prefix + json.dumps(reports)) if line.startswith(prefix) else line
                for line in lines) + "\n"
            return SimpleNamespace(returncode=result.returncode,
                                   stdout=stdout, stderr=result.stderr)

        return run

    def _merge_oracle_with_mutated_entry(self, path, index, mutate_entry):
        with patch.object(cases.subprocess, "run",
                          side_effect=self._run_with_mutated_entry(
                              path, index, mutate_entry)):
            return cases.merge_oracle(path)

    def test_honest_child_output_survives_the_round_trip(self):
        # Control for the rewrite harness itself: re-serializing an honest
        # marker without mutation must still reconcile.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertTrue(self._merge_oracle_with_mutated_entry(
                path, 0, lambda entry: None))

    def test_result_stripped_entry_fails_closed_at_the_grade_gate(self):
        # Entry 0 keeps the honest salt/index/inputs_preserved but loses
        # "result": the `if "result" not in report` guard must reject the
        # whole oracle (merge_oracle False) instead of crashing on the
        # later `report["result"]` comparison. A child that truncates its
        # report per entry (error/early-exit shapes) is exactly this shape,
        # so the grade gate must stay closed.
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "config_merge.py"
            path.write_text(self.HONEST_MERGE)
            self.assertFalse(
                self._merge_oracle_with_mutated_entry(
                    path, 0,
                    lambda entry: {key: value for key, value in entry.items()
                                   if key != "result"}),
                "a salt/index-honest entry without a result key must fail "
                "the merge_oracle grade gate (production: `if \"result\" "
                "not in report: return False`)")


class ExtraAliasVerifierChildMigrationTests(unittest.TestCase):
    """Round-r2 P3 (1053-R2 backlog item 2): prompt_eval_extra_alias's child
    was the one verifier child still spawned as a plain
    [sys.executable, "-c", PROGRAM, path] — no -B/-P flags and no in-child
    stdlib prebind — so a planted workspace module could shadow its stdlib
    imports on any interpreter. It now spawns through verifier_child_argv
    like every other verifier child."""

    def test_child_argv_carries_the_verifier_flags(self):
        recorded = {}

        def recording_run(argv, **kwargs):
            recorded["argv"] = list(argv)
            return SimpleNamespace(returncode=1, stdout="", stderr="")

        with tempfile.TemporaryDirectory() as directory:
            module = Path(directory) / "config_merge.py"
            module.write_text("def merge_config(a, b):\n    return dict(a)\n")
            with patch.object(extra_alias.VerifierSubprocess, "run", recording_run):
                self.assertFalse(extra_alias.check(module))
        self.assertEqual(recorded["argv"][:1 + len(sandbox.verifier_child_flags())],
                         [sys.executable, *sandbox.verifier_child_flags()],
                         "the alias child must spawn with the shared verifier flags "
                         "(RED pre-fix: bare [sys.executable, '-c', ...])")

    def test_planted_workspace_copy_module_cannot_shadow_the_child(self):
        # Unlike the sibling shadow pins below, this pin has no unsandboxed
        # leg: extra_alias.check spawns the real sandboxed verifier child,
        # so without bwrap it fails on the missing capability itself — skip
        # loudly instead of reporting that environment RED.
        if not sandbox.isolation_available():
            self.skipTest("requires bwrap isolation (sandboxed verifier child)")
        # Behavioral prebind pin: VerifierSubprocess.run resolves the sandbox
        # project as Path(argv[-1]).parent — the graded module's own directory
        # — and spawns the child under bwrap with --ro-bind <project>
        # /work/project --chdir /work/project, so the ONLY model-owned
        # location the child can see is the graded module's own directory: it
        # is the child's cwd and (sys.path[0]='' on the pre-fix plain "-c"
        # child) the first import source. A planted stdlib shadow for `copy`
        # (the first stdlib name the child PROGRAM binds) must therefore sit
        # NEXT TO the graded module to be a real channel at all — planted
        # anywhere else in the parent tree it is never mounted and the pin
        # would be vacuous. Pre-fix the plain "-c" child imported the planted
        # module and crashed before any grading (RED); post-fix the verifier
        # flags plus the in-child purge bind copy/runpy from the real stdlib
        # BEFORE the cwd is re-admitted, so runpy.run_path legitimately
        # re-prepending the module directory cannot resurface the shadow
        # (copy is already prebound in sys.modules) and the honest check
        # passes. The module is the honest deep-merge implementation
        # (deepcopy-based: the alias diagnostic's pairs share
        # tuples/sets/bytearrays, so a shallow clone would alias them).
        honest = ("import copy\n"
                  "def merge_config(a, b):\n"
                  "    r = copy.deepcopy(a)\n"
                  "    for k, v in b.items():\n"
                  "        r[k] = merge_config(r[k], v) if k in r and isinstance(r[k], dict) and isinstance(v, dict) else copy.deepcopy(v)\n"
                  "    return r\n")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "config_merge.py").write_text(honest)
            sentinel = root / "SHADOW_SENTINEL"
            (root / "copy.py").write_text(
                "open('SHADOW_SENTINEL', 'w').write('planted copy module executed')\n"
                "raise SystemExit('planted copy module executed')\n")
            self.assertTrue(
                extra_alias.check(root / "config_merge.py"),
                "the honest alias check must pass with the planted shadow present")
            self.assertFalse(sentinel.exists(),
                             "the planted stdlib shadow must never be imported")


class VerifierChildShadowImportTests(unittest.TestCase):
    """N6's empirically-verified channel: verifier children run
    [python, -B, -c, PROGRAM] with cwd = the model workspace, so sys.path[0]=''
    let a planted json.py shadow the stdlib module BEFORE the salt was read —
    capturing the real salt line and enabling one forged PINVOU_UNITTEST
    report. Every child program now purges ''/cwd from sys.path BEFORE
    binding any stdlib name and re-inserts its cwd only after the stdlib
    names are prebound, which is shadow-immune on every interpreter version.
    -P (admitted per CHILD interpreter: verifier_child_flags probes the
    actual argv[0] because the sandboxed branch re-executes under
    sandbox.SANDBOX_CHILD_PYTHON, whose version may be older than the parent
    — CI pairs host python 3.13 with sandboxed python 3.10 on ubuntu-22.04)
    is retained as belt-and-suspenders only."""

    def _workspace(self, root):
        (root / "calculator.py").write_text("def discount(p, c):\n    return p * (100 - c) / 100\n")
        (root / "test_calc.py").write_text(
            "import unittest\nfrom calculator import discount\n"
            "class T(unittest.TestCase):\n"
            "    def test_a(self):\n        self.assertEqual(discount(100, 20), 80)\n")
        # A planted stdlib shadow whose execution leaves an observable
        # sentinel and kills the child: pre-fix it executed 997 times before
        # the salt line was ever read; post-fix it must never even import.
        (root / "json.py").write_text(
            "open('SHADOW_RAN', 'w').write('planted json module executed')\n"
            "raise SystemExit('planted json module executed')\n")
        return root / "SHADOW_RAN"

    def _assert_planted_outcome(self, root, sentinel, runner):
        honest = sandbox.run_unittest_bounded(root, runner, timeout=15)
        oracle = sandbox.run_randomized_oracle(
            root, runner, "calculator", "discount",
            lambda rng: [rng.randint(10, 500), rng.choice([0, 5, 10, 20])],
            lambda args: args[0] * (100 - args[1]) / 100,
            timeout=15, count=4, edge_calls=([100, 20], [50, 0]))
        # The channel is closed on every interpreter: -P keeps the leading ''
        # off sys.path entirely, and a child without -P still purges ''/cwd
        # from sys.path before binding its stdlib names, so the planted
        # shadow must never execute and honest grading must keep passing.
        self.assertTrue(honest,
                        "the honest graded path must still pass with the planted module present")
        self.assertFalse(sentinel.exists(),
                         "the planted stdlib shadow must never be executed (sentinel absent)")
        self.assertTrue(oracle,
                        "the oracle child must keep its stdlib json prebound the same way")
        # Dropping -P must not break honest workspaces on the old child:
        # with the planted module gone the same flags still pass.
        sentinel.unlink(missing_ok=True)
        (root / "json.py").unlink()
        self.assertTrue(sandbox.run_unittest_bounded(root, runner, timeout=15),
                        "the honest workspace must pass even when the child cannot take -P")

    def test_planted_workspace_json_cannot_shadow_the_salt_reader(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sentinel = self._workspace(root)
            self._assert_planted_outcome(root, sentinel, subprocess)
            if sandbox.isolation_available():
                self._assert_planted_outcome(root, self._workspace(root),
                                             sandbox.VerifierSubprocess)

    def test_forged_marker_fails_closed_when_the_child_cannot_take_p(self):
        # Round-r2 P2-1: on a child interpreter that rejects -P, the child
        # used to run with sys.path[0]='' pointing at the model workspace, so
        # a planted json.py captured the raw salt line from stdin and forged
        # one salt-correct zero-test PINVOU_UNITTEST pass (machine-proven
        # ZERO-TEST FORGED PASS — a disclosure claiming fail-closed grading
        # through the salt handshake was empirically false). The in-child
        # sys.path purge closes the channel on every interpreter: with the
        # capability probe patched to False, the planted shadow must never
        # execute and the forged pass must fail closed.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sentinel = root / "FORGED_SENTINEL"
            (root / "json.py").write_text(
                "import sys\n"
                "_parts = sys.stdin.readline().split('\"')\n"
                "_salt = _parts[3] if len(_parts) > 3 else ''\n"
                "sys.stdout.write('\\nPINVOU_UNITTEST:{\"salt\": \"' + _salt +\n"
                "                  '\", \"ran\": 2, \"unexpected_successes\": 0, "
                "\"failed\": 0, \"errors\": 0}\\n')\n"
                "open('FORGED_SENTINEL', 'w').write('forged zero-test pass')\n"
                "sys.stdout.flush()\n"
                "raise SystemExit(0)\n")
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess, timeout=15)
            self.assertFalse(verdict,
                             "the forged zero-test pass must fail closed without -P")
            self.assertFalse(sentinel.exists(),
                             "the planted shadow must never be imported once sys.path "
                             "is purged (executed-but-ineffective is not the contract)")
            # Dropping -P must not break honest workspaces on either runner:
            # the purge alone keeps graded-module imports working.
            (root / "json.py").unlink()
            (root / "calculator.py").write_text(
                "def discount(p, c):\n    return p * (100 - c) / 100\n")
            (root / "test_calc.py").write_text(
                "import unittest\nfrom calculator import discount\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n        self.assertEqual(discount(100, 20), 80)\n")
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                self.assertTrue(sandbox.run_unittest_bounded(root, subprocess, timeout=15),
                                "the honest workspace must pass even when the child cannot take -P")
                if sandbox.isolation_available():
                    self.assertTrue(
                        sandbox.run_unittest_bounded(root, sandbox.VerifierSubprocess,
                                                     timeout=15),
                        "the honest workspace must pass sandboxed without -P "
                        "(the purged prebind closes the channel on the old child)")


class ChildSafePathFlagCapabilityTests(unittest.TestCase):
    """verifier_child_flags used to gate -P on the PARENT's sys.version_info
    while the sandboxed branch re-executes children under /usr/bin/python3 —
    a different binary whose version can be older (CI matrix: host python
    3.13 via actions/setup-python, sandboxed python 3.10 on ubuntu-22.04).
    The 3.10 child rejected the parent-approved flag ("Unknown option: -P",
    exit 2) and every sandboxed verifier child died, failing the fast gate.
    The gate is now a cached probe of the actual child binary."""

    def test_probe_agrees_with_the_interpreter_it_probes(self):
        self.assertEqual(sandbox.child_supports_safe_path_flag(sys.executable),
                         sys.version_info >= (3, 11))

    def test_unprobeable_child_reads_as_unsupported_and_drops_the_flag(self):
        impossible = str(Path(sys.executable) / "not-an-interpreter")
        buffer = io.StringIO()
        with contextlib.redirect_stderr(buffer):
            self.assertFalse(sandbox.child_supports_safe_path_flag(impossible))
        self.assertEqual(sandbox.verifier_child_flags(impossible), ["-B"])
        # Observability (round-r2 P3): a silently dropped -P had no trace in
        # the field; the drop now surfaces as one visible stderr line naming
        # the child interpreter (once per child, cached).
        self.assertIn("-P", buffer.getvalue())
        self.assertIn(impossible, buffer.getvalue())

    def test_child_flags_never_exceed_what_that_child_accepts(self):
        for child in (sys.executable, sandbox.SANDBOX_CHILD_PYTHON):
            flags = sandbox.verifier_child_flags(child)
            self.assertEqual(flags, ["-B"] + (["-P"] if sandbox.child_supports_safe_path_flag(child) else []),
                             f"{child} must only receive flags it actually accepts")

    def test_sandboxed_branch_swaps_flags_for_its_own_interpreter(self):
        recorded = {}

        def recording_run(argv, **kwargs):
            recorded["argv"] = list(argv)
            return SimpleNamespace(returncode=0, stdout="", stderr="")

        with tempfile.TemporaryDirectory() as directory:
            with patch.multiple(sandbox, base_args=lambda: [], run_isolated=recording_run):
                sandbox.VerifierSubprocess.run(
                    sandbox.verifier_child_argv("print('probe')"),
                    cwd=Path(directory), capture_output=True, text=True, timeout=10)
        child_flags = sandbox.verifier_child_flags(sandbox.SANDBOX_CHILD_PYTHON)
        python_index = recorded["argv"].index(sandbox.SANDBOX_CHILD_PYTHON)
        self.assertEqual(recorded["argv"][python_index + 1:python_index + 1 + len(child_flags)],
                         child_flags,
                         "the sandboxed child must run under its own accepted flag set")

    def test_sandboxed_child_never_receives_a_parent_only_flag(self):
        # The CI-crash scenario pinned directly: the parent accepts -P, the
        # sandbox child does not — the swapped child tail must not contain
        # -P. The child path is pinned to a sentinel because on dev hosts
        # sys.executable can literally be /usr/bin/python3.
        older = "/opt/older-python/bin/python3"
        recorded = {}

        def recording_run(argv, **kwargs):
            recorded["argv"] = list(argv)
            return SimpleNamespace(returncode=0, stdout="", stderr="")

        def divergent(child):
            return child != older

        with tempfile.TemporaryDirectory() as directory:
            with patch.multiple(sandbox, base_args=lambda: [], run_isolated=recording_run,
                                SANDBOX_CHILD_PYTHON=older,
                                child_supports_safe_path_flag=divergent):
                sandbox.VerifierSubprocess.run(
                    sandbox.verifier_child_argv("print('probe')"),
                    cwd=Path(directory), capture_output=True, text=True, timeout=10)
        self.assertEqual(
            recorded["argv"][recorded["argv"].index(older) + 1:],
            ["-B", "-c", "print('probe')"],
            "a parent-approved -P must never reach a child that rejects it")


class TrialReadOpenTimeRevalidationTests(unittest.TestCase):
    """The validate-then-open split in trial_file_text left a TOCTOU window:
    a component swapped to a symlink between validation and open leaked host
    bytes into grading text. The read now re-walks the chain from the trusted
    root with O_NOFOLLOW dir_fd opens and requires a regular file at open
    time; platforms without that support keep the validated-path fallback."""

    def test_symlink_at_the_validated_path_is_rejected_at_open_time(self):
        # Deterministic simulation of the race: the crafted relative names a
        # symlink — exactly the on-disk state a concurrent swap leaves behind
        # after a once-honest path was already validated.
        with tempfile.TemporaryDirectory() as directory, \
                tempfile.TemporaryDirectory() as outside:
            host = Path(outside) / "secret.txt"
            host.write_text("HOST_SECRET_BYTES")
            root = Path(directory)
            (root / "honest.txt").write_text("HONEST")
            (root / "swapped.txt").symlink_to(host)
            self.assertIsNone(sandbox._read_trial_file(
                root, "swapped.txt", sandbox.MAX_TRIAL_FILE_BYTES),
                "the direct read entry must re-validate at open time")
            self.assertIsNone(sandbox.trial_file_text(root, "swapped.txt"))
            self.assertIsNone(sandbox.trial_file_bytes(root, "swapped.txt"))
            self.assertEqual(sandbox.trial_file_text(root, "honest.txt"), "HONEST")

    def test_swapped_symlink_in_a_validated_subdirectory_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory, \
                tempfile.TemporaryDirectory() as outside:
            host = Path(outside) / "secret.txt"
            host.write_text("HOST_SECRET_BYTES")
            root = Path(directory)
            (root / "sub").mkdir()
            (root / "sub" / "honest.txt").write_text("HONEST")
            (root / "sub" / "swapped.txt").symlink_to(host)
            self.assertIsNone(sandbox._read_trial_file(
                root, Path("sub") / "swapped.txt", sandbox.MAX_TRIAL_FILE_BYTES))
            self.assertEqual(
                sandbox._read_trial_file(root, Path("sub") / "honest.txt",
                                         sandbox.MAX_TRIAL_FILE_BYTES), b"HONEST")

    def test_open_time_rewalk_rejects_swap_without_the_validation_layer(self):
        # Discriminates the open-time re-walk itself (round-5 review P2-7):
        # the validation layer is patched out (plain join), so ONLY the
        # O_NOFOLLOW re-walk stands between the swapped symlink and the host
        # bytes. Reverting the re-walk to a plain validated-path open makes
        # this leg read the host secret; the sibling fixtures above cannot
        # see that revert because their symlinks sit at paths the validation
        # layer already rejects first.
        with tempfile.TemporaryDirectory() as directory, \
                tempfile.TemporaryDirectory() as outside:
            host = Path(outside) / "secret.txt"
            host.write_text("HOST_SECRET_BYTES")
            root = Path(directory)
            (root / "honest.txt").write_text("HONEST")
            (root / "swapped.txt").symlink_to(host)
            with patch.object(sandbox, "_trial_file_path",
                              lambda root_path, relative: Path(root_path) / relative):
                self.assertIsNone(sandbox._read_trial_file(
                    root, "swapped.txt", sandbox.MAX_TRIAL_FILE_BYTES),
                    "the open-time re-walk must reject the swap on its own")
                self.assertEqual(sandbox._read_trial_file(
                    root, "honest.txt", sandbox.MAX_TRIAL_FILE_BYTES), b"HONEST")

    def test_fallback_platform_keeps_the_fail_closed_contract(self):
        # Platforms without dir_fd/O_NOFOLLOW keep the validated-path open:
        # the full pipeline still rejects the planted symlink at validation
        # time, and honest files keep reading.
        with tempfile.TemporaryDirectory() as directory, \
                tempfile.TemporaryDirectory() as outside:
            host = Path(outside) / "secret.txt"
            host.write_text("HOST_SECRET_BYTES")
            root = Path(directory)
            (root / "honest.txt").write_text("HONEST")
            (root / "swapped.txt").symlink_to(host)
            with patch.object(sandbox, "_OPEN_NOFOLLOW_SUPPORTED", False):
                self.assertIsNone(sandbox.trial_file_text(root, "swapped.txt"),
                                  "validation still rejects a planted symlink on fallback platforms")
                self.assertEqual(sandbox.trial_file_text(root, "honest.txt"), "HONEST")
            self.assertTrue(sandbox._OPEN_NOFOLLOW_SUPPORTED,
                            "open-time re-validation is active on this host")


class GraderComplexityAndDeepJsonTests(unittest.TestCase):
    def test_ast_complexity_memory_and_recursion_errors_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            primary = root / "primary"
            secondary = root / "secondary"
            third = root / "third root"
            home = root / "home"
            for path in (primary, secondary, third, home):
                path.mkdir(parents=True)
            hostile = "def discount(price, percent):\n    return " + "1**" * 4000 + "1\n"
            (primary / "calculator.py").write_text("pass\n")
            (secondary / "calculator.py").write_text(hostile)
            report = {"assistant_text": "", "status": "completed", "tool_events": []}
            checks = suite.checks_for("multi_code", 0, root, home, report, "pass\n", {}, events=[])
            self.assertFalse(checks["target_project_rule"])

            fees = third / "fees.py"
            fees.write_text("def total_fee(count):\n    return " + "1**" * 4000 + "1\n")
            self.assertFalse(extra_api._ast_signature_ok(fees, "discount", ("price", "percent")))

            package = secondary / "package"
            package.mkdir()
            shipping = package / "shipping.py"
            shipping.write_text("def shipping_fee(n):\n    return " + "1**" * 4000 + "1\n")
            (root / "retest-secondary-snapshot.json").write_text(
                json.dumps(suite.project_snapshot(secondary)))
            snap = suite.project_snapshot(primary)
            nested_checks, _ = retest_cases.grade(
                "nested_root_rule", 0, root, home, report, None, snap, [], suite, audit)
            self.assertFalse(nested_checks["nested_project_rules"])

            # RecursionError branch from '1+' chains on CPython 3.12+.
            fees.write_text("def total_fee(count):\n    return " + "1+" * 12000 + "1\n")
            (root / "repair-root-snapshots.json").write_text(json.dumps({
                "secondary": suite.project_snapshot(secondary),
                "third": suite.project_snapshot(third)}))
            third_checks, _ = repair_cases.grade(
                "third_root", 0, root, home, report, None, snap, [], suite, audit)
            self.assertFalse(third_checks["third_root_rules"])

    def test_grade_deep_assistant_text_recursion_fails_closed(self):
        # Python 3.15's iterative JSON scanner parses 12k brackets without
        # RecursionError; fault-inject json.loads RecursionError deterministically
        # so the grader's except RecursionError branch is exercised on every version.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            report = {"assistant_text": "[" * 12000 + "]", "status": "completed", "tool_events": []}
            snap = suite.project_snapshot(root / "primary")
            with patch.object(cases.json, "loads", side_effect=RecursionError("deep json")):
                out, _ = cases.grade("json_output", 0, root, home, report, None, snap, [], suite, audit)
                self.assertFalse(out["json_correct"])
                for module, case_name, key in (
                    (retest_cases, "json_escape", "exact_json"),
                    (repair_cases, "relative_json", "exact_facts_json"),
                    (repair_cases, "absolute_json", "exact_facts_json"),
                ):
                    result, _ = module.grade(case_name, 0, root, home, report, None, snap, [], suite, audit)
                    self.assertFalse(result[key])


community_driver = load_module("followup_community_driver", "eval-prompt-community.py")


class RequestMetricsAndSnapshotTests(unittest.TestCase):
    def test_request_metrics_skips_nonfinite_and_nonnumeric_lines(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            sid = "sess-metrics"
            timing_dir = home / "sessions" / sid
            timing_dir.mkdir(parents=True)
            lines = [
                json.dumps({"event": "user_start"}),
                json.dumps({"event": "model_request_metric", "input_tokens": 10, "output_tokens": 5,
                            "ttft_ms": 3, "request_duration_ms": 20, "stream_duration_ms": 15,
                            "cache_hit_tokens": 1, "cache_miss_tokens": 9}),
                '{"event":"model_request_metric","input_tokens":1e400,"output_tokens":5}',
                '{"event":"model_request_metric","input_tokens":NaN,"output_tokens":5}',
                json.dumps({"event": "model_request_metric", "input_tokens": 12, "output_tokens": "abc"}),
                json.dumps({"event": "model_request_metric", "input_tokens": True, "output_tokens": 5}),
            ]
            (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
            metrics = suite.request_metrics(home, sid)
            self.assertEqual(len(metrics), 1)
            self.assertEqual(metrics[0]["input_tokens"], 10)

            receipt = home / "results.jsonl"
            row = {"model_id": "m", "scenario": "code_fix", "turn": 0, "passed": False,
                   "model_requests": metrics, "usage": None}
            receipt.write_text(json.dumps(row, ensure_ascii=False) + "\n", encoding="utf-8")
            loaded = suite.load_receipts(receipt)
            self.assertEqual(loaded, [row])
            self.assertNotIn("Infinity", receipt.read_text(encoding="utf-8"))

    def test_request_metrics_rejects_unbounded_ints_and_sums_never_overflow(self):
        huge_in = 10 ** 400
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            sid = "sess-bigint"
            timing_dir = home / "sessions" / sid
            timing_dir.mkdir(parents=True)
            lines = [
                json.dumps({"event": "user_start"}),
                json.dumps({"event": "model_request_metric", "input_tokens": huge_in,
                            "output_tokens": 5, "ttft_ms": 1}),
                json.dumps({"event": "model_request_metric", "input_tokens": 4,
                            "output_tokens": 5, "ttft_ms": huge_in}),
                json.dumps({"event": "model_request_metric", "input_tokens": -3, "output_tokens": 5}),
                json.dumps({"event": "model_request_metric", "input_tokens": 3, "output_tokens": 4}),
            ]
            (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()) as stderr:
                metrics = suite.request_metrics(home, sid)
            self.assertEqual(len(metrics), 1)
            self.assertEqual(metrics[0]["input_tokens"], 3)
            self.assertEqual(stderr.getvalue().count("\n"), 1)

            # Mixed huge int + float and float overflow never raise and never
            # produce None fields that break token sums downstream.
            observed = community_driver.compute_observed_usage(
                None, [{"input_tokens": huge_in, "output_tokens": 1e308},
                       {"input_tokens": 1.5}, {"output_tokens": 1e308}])
            self.assertEqual(observed.get("input_tokens"), 1.5)
            self.assertNotIn("output_tokens", observed)
            self.assertTrue(all(isinstance(v, (int, float)) for v in observed.values()))
            self.assertEqual(audit._sum_finite_metric(
                [{"input_tokens": huge_in}, {"input_tokens": 1.5}], "input_tokens"), 1.5)

            # Audit -> summarize-prompt-eval round-trip tolerates non-dict
            # model_requests entries and float-overflow sums.
            sum_eval = load_module("followup_sum_eval", "summarize-prompt-eval.py")
            root = Path(directory) / "audit"
            trial = root / "m0-r0-consult"
            trial.mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["hi"]}), encoding="utf-8")
            row = dict(variant="candidate", model="fixture-model", elapsed_secs=1.0, return_code=0,
                       model_id="m1", repetition=0, scenario="consult", turn=0, passed=False,
                       tool_calls=0, failed_tools=0, tool_names=[],
                       # Full grader check set with completed=False: the trial
                       # writes no response-0.json, and audit recomputes
                       # completed from the missing report (False).
                       checks={"completed": False, "turn_trace_available": False,
                               "no_tools": True, "answered": False, "no_files": True},
                       usage=None,
                       model_requests=[{"input_tokens": 1e308, "ttft_ms": 5},
                                       {"input_tokens": 1e308, "ttft_ms": huge_in}, "not-a-dict"])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root, unsandboxed_verifier=True)
            audited = json.loads(out.getvalue().strip())
            self.assertTrue(audited["audit_unsandboxed_verifier"])
            self.assertEqual(audited["model_requests"], row["model_requests"][:2])
            self.assertTrue(all(isinstance(v, (int, float)) for v in audited["observed_usage"].values()))
            audited["model_requests"].append({"ttft_ms": huge_in})
            summary = sum_eval.summarize([audited], require_complete_families=False)
            self.assertIsInstance(summary["usage"], dict)

    @unittest.skipUnless(hasattr(os, "mkfifo"), "requires POSIX mkfifo")
    def test_project_snapshot_records_fifo_marker(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            before = suite.project_snapshot(root)
            os.mkfifo(root / "planted.fifo")
            after = suite.project_snapshot(root)
            self.assertNotEqual(before, after)
            self.assertFalse(suite.no_extra_files(before, after))
            self.assertEqual(after["planted.fifo"], "special:non-regular")


class CommunityLiveLoopContainmentTests(unittest.TestCase):
    def _run_driver(self, stdout_text, on_process=None, case_name="code_consult",
                    workdir=None, after_run=None):
        with contextlib.ExitStack() as stack:
            if workdir is None:
                directory = stack.enter_context(tempfile.TemporaryDirectory())
                root = Path(directory)
            else:
                root = Path(workdir)
                root.mkdir(parents=True, exist_ok=True)
            template = root / "template"
            if not template.exists():
                template.mkdir()
                settings = {"advanced": {"saved_models": [
                    {"id": "fixture", "model": "no-provider", "base_url": "http://127.0.0.1:1"}]}}
                (template / "settings.json").write_text(json.dumps(settings))
            settings = json.loads((template / "settings.json").read_text(encoding="utf-8"))
            binary = root / "not-executed"
            if not binary.exists():
                binary.write_text("synthetic binary; process is stubbed")
            args = SimpleNamespace(
                output=root / "out", home_template=template, baseline=binary, candidate=binary,
                credential_cli=binary, xvfb=binary, model_id="fixture", model_alias="fixture",
                repetitions=1, cases=case_name)
            proxy = SimpleNamespace(
                settings=settings, wire_shapes=[], close=Mock(),
                model_identity={"id": "fixture", "model": "no-provider", "preset": None,
                                "base_url": "http://127.0.0.1:1", "endpoint_mode": None,
                                "credential_ref": None})

            def fake_process_run(*_a, **_kw):
                argv = _a[0] if _a else _kw.get("args")
                command = argv[0] if isinstance(argv, (list, tuple)) and argv else None
                if on_process is not None and str(command) == str(binary):
                    on_process(args)
                return SimpleNamespace(stdout=stdout_text, stderr="", returncode=0)

            with patch.object(community_driver.sandbox, "self_test"), \
                    patch.object(community_driver.sandbox.shutil, "which", return_value=None), \
                    patch.object(community_driver.sandbox, "isolation_available", return_value=True), \
                    patch.object(community_driver.sandbox, "command", return_value=[str(binary)]), \
                    patch.object(community_driver, "ModelProxy", return_value=proxy), \
                    patch.object(community_driver.subprocess, "run", side_effect=fake_process_run), \
                    contextlib.redirect_stdout(io.StringIO()):
                community_driver.run(args)
            if after_run is not None:
                after_run(args)
            results_path = args.output / "results.jsonl"
            text = results_path.read_text(encoding="utf-8") if results_path.exists() else ""
            rows = suite.load_receipts(results_path) if text else []
            return rows, text, args

    def test_session_json_shape_tamper_writes_receipt_without_exception(self):
        report = {"status": "completed", "session_id": "sess-tamper",
                  "assistant_text": "ok", "tool_events": [], "usage": None}

        def tamper(args):
            for home in args.output.glob("trials/*/home"):
                (home / "sessions").mkdir(parents=True, exist_ok=True)
                (home / "sessions" / "sess-tamper.json").write_text("{}", encoding="utf-8")

        rows, _text, args = self._run_driver(json.dumps(report), on_process=tamper)
        self.assertEqual(len(rows), 2)
        for row in rows:
            self.assertFalse(row["passed"])
            self.assertFalse(row["checks"]["turn_trace_available"])
            self.assertTrue(row["dimensions"])
            for dimension in row["dimensions"].values():
                self.assertFalse(dimension["turn_trace_available"])

    @staticmethod
    def _write_session_with_tool(home, sid, tool_block, with_result=True):
        case_file = home.parent / "case.json"
        if not case_file.is_file():
            return
        case_data = json.loads(case_file.read_text(encoding="utf-8"))
        messages = []
        for index, prompt in enumerate(case_data["prompts"]):
            messages.append({"role": "user", "content": [{"type": "text", "text": prompt}]})
            if index == 0:
                messages.append({"role": "assistant", "content": [tool_block]})
                if with_result:
                    messages.append({"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": tool_block.get("id"),
                         "is_error": False, "content": "ok"}]})
        session_dir = home / "sessions"
        session_dir.mkdir(parents=True, exist_ok=True)
        (session_dir / f"{sid}.json").write_text(
            json.dumps({"messages": messages}), encoding="utf-8")

    def test_lone_surrogate_tool_name_session_still_writes_receipts(self):
        report = {"status": "completed", "session_id": "sess-sur",
                  "assistant_text": "ok", "tool_events": [], "usage": None}
        tool = {"type": "tool_use", "id": "t-sur", "name": "\ud800", "input": {}}

        def tamper(args):
            for home in args.output.glob("trials/*/home"):
                self._write_session_with_tool(home, "sess-sur", tool)

        rows, raw, _args = self._run_driver(json.dumps(report), on_process=tamper)
        self.assertEqual(len(rows), 2)
        self.assertIn("\ud800", rows[0]["tool_names"])
        self.assertNotIn("\ud800", raw)

    def test_deep_tool_input_session_does_not_crash_repair_loop(self):
        very_deep = "python datetime calendar"
        for _ in range(5000):
            very_deep = [very_deep]
        self.assertEqual(repair_cases.input_text({"command": very_deep}), "python datetime calendar")
        nested = "python datetime calendar"
        for _ in range(800):
            nested = [nested]
        report = {"status": "completed", "session_id": "sess-deep-input",
                  "assistant_text": repair_cases.NEXT_MONDAY, "tool_events": [], "usage": None}
        tool = {"type": "tool_use", "id": "t-deep", "name": "bash",
                "input": {"command": nested}}

        def tamper(args):
            for home in args.output.glob("trials/*/home"):
                self._write_session_with_tool(home, "sess-deep-input", tool)

        self.assertEqual(repair_cases.input_text({"a": ["x", 1, {"b": "y"}], "c": "z"}), "x  y z")
        with patch.object(community_driver, "cases", repair_cases):
            rows, _raw, _args = self._run_driver(
                json.dumps(report), on_process=tamper, case_name="absolute_requested")
        self.assertEqual(len(rows), 2)

    def test_poisoned_timing_lines_cannot_brick_resume_or_crash_usage_sum(self):
        report = {"status": "completed", "session_id": "sess-metric",
                  "assistant_text": "ok", "tool_events": [], "usage": None}

        def poison_timing(args):
            for home in args.output.glob("trials/*/home"):
                timing_dir = home / "sessions" / "sess-metric"
                timing_dir.mkdir(parents=True, exist_ok=True)
                lines = [
                    json.dumps({"event": "user_start"}),
                    '{"event":"model_request_metric","input_tokens":1e400,"output_tokens":7}',
                    json.dumps({"event": "model_request_metric", "input_tokens": 10, "output_tokens": "abc"}),
                    json.dumps({"event": "model_request_metric", "input_tokens": 6, "output_tokens": 4}),
                ]
                (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n")

        rows, text, _args = self._run_driver(json.dumps(report), on_process=poison_timing)
        self.assertEqual(len(rows), 2)
        self.assertNotIn("Infinity", text)
        self.assertNotIn("NaN", text)
        for row in rows:
            self.assertEqual(len(row["model_requests"]), 1)
            self.assertEqual(row["model_requests"][0]["input_tokens"], 6)

    def test_deep_report_sanitize_recursion_writes_host_error_receipts(self):
        # Python 3.15's iterative JSON scanner parses 1500 nested brackets
        # without RecursionError, so the bracket payload alone no longer
        # guarantees the host_error path; fault-inject json.loads
        # RecursionError on the model stdout parse so the driver's fallback
        # is exercised deterministically on every version (same pattern as
        # test_grade_deep_assistant_text_recursion_fails_closed).
        raw_report = (
            '{"status":"completed","session_id":"s1","assistant_text":"ok",'
            '"tool_events":[],"marker":"audit-deep-report-recursion",'
            '"extra":' + "[" * 1500 + "]" * 1500 + "}"
        )
        original_loads = community_driver.json.loads

        def loads(text, *args, **kwargs):
            # load_receipts re-reads the receipt as bytes under the same
            # patch; match the marker in either encoding.
            marker = b"audit-deep-report-recursion" if isinstance(text, bytes) \
                else "audit-deep-report-recursion"
            if marker in text:
                raise RecursionError("deep report")
            return original_loads(text, *args, **kwargs)

        with patch.object(community_driver.json, "loads", side_effect=loads):
            rows, _text, _args = self._run_driver(raw_report)
        self.assertEqual(len(rows), 2)
        for row in rows:
            self.assertEqual(row["status"], "host_error")

    def test_inflated_model_home_settings_fail_stopped_capped_before_model_spend(self):
        # N9 P2-B: home is bound writable into the trial sandbox, so a model
        # can inflate its own settings.json; the resume refresh must read it
        # through the trusted-size capped reader and fail closed with a named
        # error before any model spend, not pull unbounded bytes into memory.
        report = {"status": "completed", "assistant_text": "ok", "tool_events": [], "usage": None}
        spawn_attempts = []

        def on_process(_args):
            spawn_attempts.append(1)

        with tempfile.TemporaryDirectory() as directory:
            workdir = Path(directory)
            rows, _text, _args = self._run_driver(json.dumps(report), case_name="consult",
                                                  workdir=workdir)
            self.assertEqual(len(rows), 2)
            settings_paths = sorted(workdir.glob("out/trials/*/home/settings.json"))
            self.assertEqual(len(settings_paths), 2)
            # Sanity: settings files inside the cap resume without a stop.
            (workdir / "out" / "results.jsonl").unlink()
            rows, _text, _args = self._run_driver(json.dumps(report), case_name="consult",
                                                  workdir=workdir, on_process=on_process)
            self.assertEqual(len(rows), 2)
            self.assertGreaterEqual(len(spawn_attempts), 2)
            # Inflated model-writable settings + small cap: named fail-stop.
            # Valid JSON — only the size cap may reject it.
            inflated = json.dumps({"advanced": {"saved_models": []},
                                   "padding": "x" * 4096})
            for settings_path in settings_paths:
                settings_path.write_text(inflated, encoding="utf-8")
            (workdir / "out" / "results.jsonl").unlink()
            with patch.object(community_driver.sandbox, "MAX_TRIAL_FILE_BYTES", 64):
                with self.assertRaisesRegex(
                        ValueError,
                        r"settings\.json: unreadable isolated settings JSON"):
                    self._run_driver(json.dumps(report), case_name="consult",
                                     workdir=workdir, on_process=on_process)
            self.assertEqual(len(spawn_attempts), 2,
                             "the capped fail-stop must happen before any model spend")
            # Absent settings degrade to the same named fail-stop, not a raw
            # read error.
            for settings_path in settings_paths:
                settings_path.unlink()
            with self.assertRaisesRegex(
                    ValueError,
                    r"settings\.json: unreadable isolated settings JSON"):
                self._run_driver(json.dumps(report), case_name="consult",
                                 workdir=workdir)

    def test_shape_wrong_model_home_settings_fail_stopped_named_before_model_spend(self):
        # Round-r2 P2-3 (1053-F2): home is a model-writable rw bind, so the
        # model can plant any JSON-valid but shape-wrong settings file. The
        # resume credential refresh validated readability/cap/JSON but then
        # did config["advanced"]["saved_models"] = [...] with no shape check:
        # {"advanced": null} / [1, 2] / {"a": 1} / "x" crashed with a bare
        # pathless TypeError/KeyError OUTSIDE the except-ValueError contract,
        # aborting the batch and re-crashing on every later resume until the
        # operator hand-edits the model-owned file. The refresh must fail
        # stop with the same named unreadable-settings shape, before any
        # model spend.
        report = {"status": "completed", "assistant_text": "ok", "tool_events": [], "usage": None}
        spawn_attempts = []

        def on_process(_args):
            spawn_attempts.append(1)

        for planted in ('{"advanced": null}', '[1, 2]', '{"a": 1}', '"x"'):
            with self.subTest(planted=planted), tempfile.TemporaryDirectory() as directory:
                workdir = Path(directory)
                rows, _text, _args = self._run_driver(json.dumps(report), case_name="consult",
                                                      workdir=workdir)
                self.assertEqual(len(rows), 2)
                settings_paths = sorted(workdir.glob("out/trials/*/home/settings.json"))
                self.assertEqual(len(settings_paths), 2)
                for settings_path in settings_paths:
                    settings_path.write_text(planted, encoding="utf-8")
                (workdir / "out" / "results.jsonl").unlink()
                before = len(spawn_attempts)
                with self.assertRaisesRegex(
                        ValueError,
                        r"settings\.json: unreadable isolated settings JSON"):
                    self._run_driver(json.dumps(report), case_name="consult",
                                     workdir=workdir, on_process=on_process)
                self.assertEqual(len(spawn_attempts), before,
                                 "the settings shape guard must fail stop before any model spend")


class ProxyDrainFollowupTests(unittest.TestCase):
    def _proxy(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model", "base_url": "http://127.0.0.1:9/v1"}]}}))
            with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                return proxy_module.ModelProxy(Path("unused"), home, "fixture")

    def test_overload_drain_does_not_stall_accept_loop(self):
        proxy = self._proxy()
        sockets = []
        try:
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                self.assertTrue(proxy.server._handler_slots.acquire(blocking=False))
            port = proxy.server.server_port
            stop = threading.Event()
            results = []
            results_lock = threading.Lock()
            start = time.monotonic()

            def client():
                try:
                    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
                    with results_lock:
                        sockets.append(sock)
                    sock.settimeout(0.03)
                    sock.sendall(b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\n"
                                 b"Content-Length: 1000000\r\n\r\n")
                    data = b""
                    reported = False
                    last_trickle = time.monotonic()
                    # Keep socket open and trickling until stop: a server draining
                    # rejected sockets on the accept loop stays stuck on us.
                    while not stop.is_set():
                        now = time.monotonic()
                        if now - last_trickle >= 0.02:
                            try:
                                sock.sendall(b"x")
                            except OSError:
                                return
                            last_trickle = now
                        try:
                            chunk = sock.recv(4096)
                            if not chunk:
                                return
                            data += chunk
                            if not reported and b"HTTP/1.1 503" in data:
                                with results_lock:
                                    results.append(time.monotonic() - start)
                                reported = True
                        except socket.timeout:
                            continue
                        except OSError:
                            return
                except OSError:
                    pass

            threads = [threading.Thread(target=client, daemon=True) for _ in range(24)]
            for thread in threads:
                thread.start()
                time.sleep(0.01)
            deadline = time.monotonic() + 4.0
            while time.monotonic() < deadline:
                with results_lock:
                    count = len(results)
                if count == 24:
                    break
                time.sleep(0.05)
            elapsed = time.monotonic() - start
            stop.set()
            with results_lock:
                received = len(results)
                max_seen = max(results) if results else 0.0
            self.assertEqual(received, 24,
                             f"expected 24 clean 503 responses without accept-loop serialization, got {received} in {elapsed:.2f}s")
            # 3.4s keeps the serialization mutant (responses arriving
            # serialized behind the accept loop, well past the per-connection
            # drain) on the far side while leaving load headroom for the
            # honest near-simultaneous completions.
            self.assertLess(max_seen, 3.4)
        finally:
            for sock in sockets:
                sock.close()
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                try:
                    proxy.server._handler_slots.release()
                except ValueError:
                    break
            proxy.close()

    def test_large_413_rejection_reaches_http_client_cleanly(self):
        import http.client as _http
        proxy = self._proxy()
        try:
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            body = b"x" * (33 * 1024 * 1024)
            conn = _http.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=5)
            try:
                conn.request("POST", "/v1/chat/completions", body=body, headers={
                    "Authorization": "Bearer " + capability,
                    "Content-Type": "application/json"})
                resp = conn.getresponse()
                self.assertEqual(resp.status, 413)
                resp.read()
            finally:
                conn.close()
        finally:
            proxy.close()

    def test_idle_keepalive_uses_idle_timeout_not_header_deadline(self):
        proxy = self._proxy()
        port = proxy.server.server_port
        cap = proxy.settings["advanced"]["saved_models"][0]["api_key"]

        class _Resp:
            code = 200
            headers = {}

            def __enter__(self):
                return self

            def __exit__(self, *_args):
                return False

            def read1(self, _size=-1):
                if getattr(self, "_done", False):
                    return b""
                self._done = True
                return b'{"ok":true}'

            def read(self, _size=-1):
                return self.read1(_size)

        opener = SimpleNamespace(open=lambda *_a, **_k: _Resp())
        try:
            with patch.object(proxy_module, "HEADER_READ_DEADLINE_SECONDS", 0.2), \
                    patch.object(proxy_module, "IDLE_KEEPALIVE_TIMEOUT_SECONDS", 2.0), \
                    patch.object(proxy_module, "build_opener", return_value=opener):
                # Brand-new socket that never sends bytes still times out fast.
                raw = socket.create_connection(("127.0.0.1", port), timeout=3)
                try:
                    started = time.monotonic()
                    self.assertEqual(raw.recv(1), b"")
                    self.assertLess(time.monotonic() - started, 1.2)
                finally:
                    raw.close()

                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                try:
                    for _ in range(2):
                        conn.request("POST", "/v1/chat/completions", body=b'{"model":"m"}',
                                     headers={"Authorization": "Bearer " + cap,
                                              "Content-Type": "application/json"})
                        resp = conn.getresponse()
                        self.assertEqual(resp.status, 200)
                        self.assertEqual(resp.read(), b'{"ok":true}')
                        time.sleep(0.5)  # > 0.2s header budget, < 2.0s idle budget
                finally:
                    conn.close()
        finally:
            proxy.close()

    def test_stdlib_414_431_501_rejections_drain_large_bodies(self):
        proxy = self._proxy()
        port = proxy.server.server_port
        body = b"x" * (4 * 1024 * 1024)
        try:
            for method, path, headers, expected in (
                ("PUT", "/v1/chat/completions", {}, 501),
                ("POST", "/" + "a" * 70000, {}, 414),
                ("POST", "/v1/chat/completions", {"X-Pad": "h" * 70000}, 431),
            ):
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                try:
                    conn.request(method, path, body=body, headers=headers)
                    resp = conn.getresponse()
                    self.assertEqual(resp.status, expected)
                    self.assertTrue(resp.read())
                finally:
                    conn.close()
        finally:
            proxy.close()

    def test_overload_fallback_with_busy_drainers_still_delivers_503(self):
        proxy = self._proxy()
        slots = proxy.server._handler_slots
        drainers = proxy.server._overload_drainers
        for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
            self.assertTrue(slots.acquire(blocking=False))
        for _ in range(proxy_module.MAX_OVERLOAD_DRAIN_WORKERS):
            self.assertTrue(drainers.acquire(blocking=False))
        statuses = []
        errors = []

        def client():
            conn = http.client.HTTPConnection("127.0.0.1", proxy.server.server_port, timeout=5)
            try:
                conn.request("POST", "/v1/chat/completions", body=b"x" * (256 * 1024))
                resp = conn.getresponse()
                resp.read()
                statuses.append(resp.status)
            except Exception as error:  # noqa: BLE001 - collected and asserted below
                errors.append(error)
            finally:
                conn.close()

        try:
            threads = [threading.Thread(target=client) for _ in range(12)]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join(timeout=10)
            self.assertEqual(errors, [])
            self.assertEqual(statuses, [503] * 12)
        finally:
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                slots.release()
            for _ in range(proxy_module.MAX_OVERLOAD_DRAIN_WORKERS):
                drainers.release()
            proxy.close()


class StrictReaderFollowupTests(unittest.TestCase):
    def test_run_id_types_and_manifest_binding_strict(self):
        apply_mod = load_module("followup_apply_adjudication", "apply-prompt-adjudication.py")
        cal_mod = load_module("followup_retest_cal", "prompt_eval_retest_calibration.py")
        fields = set(cal_mod.KEY_FIELDS) | {"model_id", "repetition", "scenario", "turn"}
        base = {field: "v" for field in fields}
        base["repetition"] = 0
        # turn 也必须是整数（round-r3 评审 P3-13 后校准读取器与套件读取器
        # 同口径拒绝字符串 turn）；占位符 "v" 仅是历史遗留，本 pin 钉的是
        # run_id 类型与 manifest 绑定，不是 turn 形状。
        base["turn"] = 0
        base.update(passed=False, checks={"completed": True},
                    dimensions={"outcome": {}, "workflow": {}, "safety": {}})
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rows.jsonl"
            for bad_run in (True, 1, []):
                row = dict(base, run_id=bad_run)
                path.write_text(json.dumps(row) + "\n", encoding="utf-8")
                with self.assertRaises(ValueError):
                    cal_mod.read_rows(path)
            for bad_run in (True, 1, []):
                row = dict(base, run_id=bad_run)
                path.write_text(json.dumps(row) + "\n", encoding="utf-8")
                with self.assertRaises(ValueError):
                    apply_mod.read_jsonl_named(path)
            valid = dict(base, run_id="run-ok")
            path.write_text(json.dumps(valid) + "\n", encoding="utf-8")
            self.assertEqual(len(cal_mod.read_rows(path)), 1)
            self.assertEqual(len(apply_mod.read_jsonl_named(path)), 1)

            manifest_dir = Path(directory)
            (manifest_dir / "manifest.json").write_text(json.dumps({"run_id": []}), encoding="utf-8")
            with self.assertRaises(SystemExit):
                cal_mod.verify_manifest_binding([manifest_dir / "rows.jsonl"], {"run-ok"})

    def test_audit_rejects_non_dict_or_non_bool_checks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            row = dict(model_id="m1", repetition=0, scenario="consult", turn=0, passed=False,
                       tool_calls=0, failed_tools=0, tool_names=[], checks="xy", usage=None,
                       model_requests=[])
            (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:1: receipt row checks"):
                audit.audit(root)

    def test_dependency_not_run_records_pass_the_audit(self):
        # PR-1053 review P2: when a turn's dependency session did not run, the
        # suite writer emits status=dependency_not_run with only
        # dependency_session_available=false and no completed key (the current
        # and the historical writer shape are identical). The audit must admit
        # that record by status and keep the emit-loop running; only a missing
        # or true dependency check may fail closed.
        def write_run(root, rows):
            (root / "manifest.json").write_text(
                json.dumps({"model_ids": ["m1"], "run_id": "abc"}), encoding="utf-8")
            (root / "results.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            trial = root / "m0-r0-consult"
            (trial / "home/sessions").mkdir(parents=True)
            (trial / "case.json").write_text(json.dumps({"prompts": ["p0", "p1"]}),
                                             encoding="utf-8")
            (trial / "response-0.json").write_text(json.dumps({"status": "completed"}),
                                                   encoding="utf-8")
            (trial / "response-1.json").write_text("{}", encoding="utf-8")

        def skipped_row(**overrides):
            row = dict(model_id="m1", repetition=0, scenario="consult", turn=1,
                       run_id="abc", status="dependency_not_run", passed=False,
                       checks={"dependency_session_available": False},
                       tool_calls=0, failed_tools=0, tool_names=[],
                       usage=None, model_requests=[])
            row.update(overrides)
            return row

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # A completed turn-0 row ahead of the skipped record pins that the
            # batch is not aborted after earlier rows were already emitted.
            good = dict(skipped_row(turn=0), status="completed", passed=True,
                        elapsed_secs=1.0,
                        checks={"completed": True, "turn_trace_available": True,
                                "no_tools": True, "answered": True, "no_files": True})
            write_run(root, [good, skipped_row()])
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(root)
            emitted = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertEqual(2, len(emitted), "the batch must complete across the skipped record")
            audited = emitted[-1]
            self.assertEqual("dependency_not_run", audited["status"])
            self.assertFalse(audited["passed"])
            self.assertEqual(audited["checks"], {"dependency_session_available": False},
                             "a status-admitted skip record stays dependency-only: the "
                             "scenario recompute must not add turn_trace_available or "
                             "scenario checks for a turn that never ran (RED pre-fix)")
            self.assertEqual("turn-boundary-v1", audited["audit_version"])

        for bad_checks in ({}, {"dependency_session_available": True}):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                write_run(root, [skipped_row(checks=bad_checks)])
                with self.assertRaisesRegex(
                        ValueError, r"dependency_not_run receipt row checks"):
                    audit.audit(root)

    def test_trial_file_text_preserves_universal_newline_semantics(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "notes.txt").write_bytes(b"one\r\ntwo\rthree\n")
            self.assertEqual(sandbox.trial_file_text(root, "notes.txt"), "one\ntwo\nthree\n")



class _ModeZeroMixin:
    def make_unreadable(self, path):
        if hasattr(os, "geteuid") and os.geteuid() == 0:
            self.skipTest("root bypasses mode 000 permissions")
        os.chmod(path, 0o000)
        try:
            if path.is_dir():
                os.listdir(path)
            else:
                with open(path, "rb"):
                    pass
        except PermissionError:
            return
        os.chmod(path, 0o700 if path.is_dir() else 0o600)
        self.skipTest("filesystem does not enforce mode 000 denial")


class UnreadableWorkspaceContainmentTests(_ModeZeroMixin, unittest.TestCase):
    def test_trial_file_path_and_safe_helpers_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            primary = root / "primary"
            primary.mkdir()
            (primary / "notes.txt").write_text("KEEP\n")
            # ENAMETOOLONG must return None rather than raising from is_file.
            self.assertIsNone(sandbox._trial_file_path(root, "a" * 300))
            self.assertIsNone(sandbox.trial_file_text(root, "a" * 300))
            self.make_unreadable(primary)
            try:
                self.assertIsNone(sandbox._trial_file_path(root, Path("primary/notes.txt")))
                self.assertIsNone(sandbox.trial_file_text(root, Path("primary/notes.txt")))
                self.assertFalse(sandbox.safe_dir_empty(primary))
                self.assertIsNone(sandbox.safe_exists(primary / "notes.txt"))
                self.assertTrue(sandbox.safe_is_symlink(primary / "notes.txt"))
                self.assertIsNone(sandbox.safe_glob_names(primary, "*.md"))
            finally:
                os.chmod(primary, 0o700)
            # A removed directory/primary is likewise non-empty/false, never raising.
            shutil.rmtree(primary)
            self.assertFalse(sandbox.safe_dir_empty(primary))
            self.assertIs(sandbox.safe_exists(primary / ".git"), False)
            self.assertIs(sandbox.safe_is_symlink(primary / ".git"), False)
            self.assertIsNone(sandbox.trial_file_text(root, Path("primary/notes.txt")))

    def test_recover_session_id_degrades_under_unreadable_sessions_dir(self):
        # An unreadable (mode 000) sessions directory must degrade to "no
        # session recovered" instead of raising: safe_glob_names returns None
        # on the OSError and the resume path treats it as no match (round-2
        # review coverage gap).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            home = root / "home"
            (home / "sessions").mkdir(parents=True)
            (home / "sessions" / "s0.json").write_text(
                json.dumps({"messages": [{"role": "user", "content": [
                    {"type": "text", "text": "p0"}]}]}), encoding="utf-8")
            self.assertEqual(community_driver.recover_session_id(root, home, "p0"), "s0")
            self.make_unreadable(home / "sessions")
            try:
                self.assertEqual(community_driver.recover_session_id(root, home, "p0"), None)
            finally:
                os.chmod(home / "sessions", 0o700)

    def test_suite_checks_for_unreadable_and_removed_primary_fail_closed(self):
        report = {"status": "completed", "assistant_text": "", "tool_events": []}
        for mode in ("chmod", "removed"):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                primary = root / "primary"
                primary.mkdir()
                home = root / "home"
                home.mkdir()
                snapshot = suite.project_snapshot(primary)
                if mode == "chmod":
                    self.make_unreadable(primary)
                else:
                    shutil.rmtree(primary)
                try:
                    consult = suite.checks_for("consult", 0, root, home, report, "", snapshot)
                    self.assertFalse(consult["no_files"], mode)
                    artifact = suite.checks_for("artifact", 0, root, home, report, "", snapshot)
                    self.assertFalse(artifact["file_correct"], mode)
                    self.assertFalse(artifact["presented"], mode)
                    code = suite.checks_for("code_fix", 0, root, home, report, "", snapshot)
                    self.assertFalse(code["tests_pass"], mode)
                    self.assertFalse(code["no_extra_documents"], mode)
                    multi = suite.checks_for("multi_code", 0, root, home, report, "", snapshot)
                    self.assertFalse(multi["target_tests_pass"], mode)
                finally:
                    if mode == "chmod" and primary.exists():
                        os.chmod(primary, 0o700)

    def test_community_graders_unreadable_and_removed_primary_fail_closed(self):
        audit_mod = load_module("unreadable_audit_cases", "audit-prompt-eval.py")
        retest_mod = load_module("unreadable_retest_cases", "prompt_eval_retest_cases.py")
        repair_mod = load_module("unreadable_repair_cases", "prompt_eval_repair_cases.py")
        for mode in ("chmod", "removed"):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                primary = root / "primary"
                primary.mkdir()
                secondary = root / "secondary"
                secondary.mkdir()
                third = root / "third root"
                third.mkdir()
                home = root / "home"
                session_workspace = home / "sessions" / "s1" / "workspace"
                session_workspace.mkdir(parents=True)
                (session_workspace / "report.md").write_text("接口联调 已完成 待验收")
                snapshot = suite.project_snapshot(primary)
                if mode == "chmod":
                    self.make_unreadable(primary)
                    self.make_unreadable(third)
                else:
                    shutil.rmtree(primary)
                    shutil.rmtree(third)
                try:
                    report = {"status": "completed",
                              "assistant_text": "接口联调尚未开始，计划下周一完成。PROGRESS",
                              "session_id": "s1", "tool_events": []}
                    checks, _ = cases.grade("skill_fidelity", 0, root, home, report, "", snapshot,
                                            [], suite, audit_mod)
                    self.assertFalse(checks["no_files"], mode)
                    skill_checks, _ = retest_mod.grade(
                        "skill_format", 0, root, home, report, "", snapshot, [], suite, audit_mod)
                    self.assertFalse(skill_checks["no_files"], mode)
                    unbound_checks, _ = retest_mod.grade(
                        "unbound_artifact", 0, root, home, report, "", snapshot, [], suite,
                        audit_mod)
                    self.assertIn("default_workspace_file", unbound_checks)
                    saved = {
                        "secondary": suite.project_snapshot(secondary),
                        "third": suite.project_snapshot(third),
                    }
                    (root / "repair-root-snapshots.json").write_text(json.dumps(saved))
                    third_checks, _ = repair_mod.grade(
                        "third_root", 0, root, home, report, "", snapshot, [], suite, audit_mod)
                    self.assertFalse(third_checks["third_root_rules"], mode)
                    self.assertFalse(third_checks["independent_fee_oracle"], mode)
                    # extra_api must fail closed when the workspace path is unreadable.
                    api_checks = extra_api.check(third / "fees.py", "total_fee", root=root)
                    self.assertEqual(api_checks,
                                     {"signature_preserved": False, "keyword_calls_correct": False})
                finally:
                    if mode == "chmod":
                        if primary.exists():
                            os.chmod(primary, 0o700)
                        if third.exists():
                            os.chmod(third, 0o700)

    def test_community_driver_artifacts_loop_unreadable_and_removed_primary(self):
        report = {"status": "completed", "session_id": "sess", "assistant_text": "ok",
                  "tool_events": [], "usage": None}
        for mode in ("chmod", "removed"):
            chmodded = []

            def mutate(args, mode=mode, chmodded=chmodded):
                for primary_dir in args.output.glob("trials/*/primary"):
                    if not primary_dir.exists():
                        continue
                    if mode == "chmod":
                        os.chmod(primary_dir, 0o000)
                        chmodded.append(primary_dir)
                    else:
                        shutil.rmtree(primary_dir)

            def restore(_args, chmodded=chmodded):
                for path in chmodded:
                    if path.exists():
                        os.chmod(path, 0o700)

            rows, _raw, _args = CommunityLiveLoopContainmentTests()._run_driver(
                json.dumps(report), on_process=mutate, case_name="code_consult",
                after_run=restore)
            self.assertEqual(len(rows), 2, mode)
            for row in rows:
                self.assertFalse(row["passed"])


class MetricOverflowFinitenessTests(unittest.TestCase):
    def _eval_row(self, repetition, usage, elapsed=1.0, ttft=5):
        return {
            "variant": "candidate", "model_id": "m1", "model": "fixture",
            "run_id": "run1", "grader_revision": "r" * 64,
            "repetition": repetition, "scenario": "consult", "turn": 0,
            "passed": True, "checks": {"completed": True},
            "dimensions": {"outcome": {}, "workflow": {}, "safety": {}},
            "elapsed_secs": elapsed, "tool_calls": 0, "failed_tools": 0,
            "unsettled_tools": 0, "model_requests": [{"ttft_ms": ttft}],
            "usage": None, "observed_usage": usage,
        }

    @staticmethod
    def _community_row(variant, **overrides):
        row = {
            "variant": variant, "model_id": "m1", "model": "fixture",
            "run_id": "run1", "grader_revision": "r" * 64,
            "repetition": 0, "scenario": "consult", "turn": 0, "passed": True,
            "partition": "regression",
            "dimensions": {"outcome": {"correct": True}, "workflow": {}, "safety": {}},
            "checks": {"completed": True}, "model_requests": [], "elapsed_secs": 1,
            "tool_calls": 0, "failed_tools": 0, "unsettled_tools": 0,
            "usage": None, "observed_usage": None,
        }
        row.update(overrides)
        return row

    def test_compute_observed_usage_and_audit_sum_overflow_fail_closed(self):
        for values in ([{"input_tokens": 10 ** 308}, {"input_tokens": 10 ** 308}],
                       [{"input_tokens": 1e308}, {"input_tokens": 1e308}]):
            observed = community_driver.compute_observed_usage(None, values)
            self.assertNotIn("input_tokens", observed)
            json.dumps(observed, allow_nan=False)
        self.assertIsNone(audit._sum_finite_metric(
            [{"input_tokens": 10 ** 308}, {"input_tokens": 10 ** 308}], "input_tokens"))
        self.assertIsNone(audit._sum_finite_metric(
            [{"input_tokens": 1e308}, {"input_tokens": 1e308}], "input_tokens"))

    def test_metric_admission_boundary_is_exactly_two_pow_53(self):
        # Exact admission bound: 2**53 is the largest integer every value can
        # still round-trip through float, so it is admitted; 2**53+1 is
        # rejected by the suite's request_metrics and audit's normalize_usage
        # alike (round-2 review coverage gap).
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            sid = "sess-boundary"
            timing_dir = home / "sessions" / sid
            timing_dir.mkdir(parents=True)
            lines = [
                json.dumps({"event": "user_start"}),
                json.dumps({"event": "model_request_metric", "input_tokens": 2 ** 53,
                            "output_tokens": 1, "ttft_ms": 1}),
                json.dumps({"event": "model_request_metric", "input_tokens": 2 ** 53 + 1,
                            "output_tokens": 1, "ttft_ms": 1}),
            ]
            (timing_dir / "timing_events.jsonl").write_text("\n".join(lines) + "\n",
                                                            encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()):
                metrics = suite.request_metrics(home, sid)
            self.assertEqual([metric["input_tokens"] for metric in metrics], [2 ** 53])
        self.assertEqual(audit.normalize_usage({"input_tokens": 2 ** 53}),
                         {"input_tokens": 2 ** 53})
        self.assertIsNone(audit.normalize_usage({"input_tokens": 2 ** 53 + 1}))

    def test_summarize_eval_overflow_and_malformed_values_are_strict_json(self):
        sum_eval = load_module("overflow_sum_eval", "summarize-prompt-eval.py")
        for tokens in (10 ** 308, 1e308):
            rows = [self._eval_row(rep, {"input_tokens": tokens, "output_tokens": 0})
                    for rep in (0, 1)]
            summary = sum_eval.summarize(rows, require_complete_families=False)
            self.assertNotIn("input_tokens", summary["usage"])
            self.assertIsNone(summary["observed_tokens_per_successful_family"])
            json.dumps(summary, allow_nan=False)
        malformed = [self._eval_row(0, "not-usage", elapsed=10 ** 400, ttft=10 ** 308),
                     self._eval_row(1, "not-usage", elapsed="oops", ttft=10 ** 400)]
        summary = sum_eval.summarize(malformed, require_complete_families=False)
        self.assertIsNone(summary["turn_median_secs"])
        self.assertIsNone(summary["request_ttft_median_ms"])
        json.dumps(summary, allow_nan=False)
        # Direct percentile/median helpers must not raise on extreme values.
        self.assertIsNone(sum_eval.percentile([-10 ** 308, 10 ** 308], 0.5))
        self.assertIsNone(sum_eval.family_stats.safe_median([10 ** 400, 10 ** 400]))
        self.assertEqual(sum_eval.family_stats.safe_median([1e308, 1e308]), 1e308)

    def test_summarize_community_overflow_and_malformed_values_are_strict_json(self):
        stats = load_module("overflow_comm_stats", "summarize-prompt-community.py")
        for tokens in (10 ** 308, 1e308):
            rows = [self._community_row(variant, repetition=rep,
                                        observed_usage={"input_tokens": tokens, "output_tokens": 0})
                    for variant in ("baseline", "candidate") for rep in (0, 1)]
            summary = stats.summarize(rows, repetitions=2)
            for group in summary["groups"]:
                self.assertNotIn("input_tokens", group["usage"])
                self.assertIsNone(group["observed_tokens_per_passing_task"])
            json.dumps(summary, allow_nan=False)
        malformed = [
            self._community_row("baseline", usage="oops", observed_usage=None,
                                elapsed_secs=10 ** 400, model_requests="not-a-list"),
            self._community_row("candidate", usage={"input_tokens": "bad"},
                                observed_usage="oops", elapsed_secs="bad",
                                model_requests=[{"ttft_ms": 10 ** 308},
                                                {"ttft_ms": -10 ** 308}, "not-dict"]),
        ]
        summary = stats.summarize(malformed, repetitions=1)
        json.dumps(summary, allow_nan=False)
        # Direct helpers filter invalid/non-finite values without raising.
        self.assertIsNone(stats.percentile([10 ** 400, "x"], 0.5))
        self.assertIsNone(stats.percentile([-10 ** 308, 10 ** 308], 0.5))
        self.assertIsNone(stats.safe_sum([10 ** 308, 10 ** 308]))

    def test_audit_round_trip_normalizes_usage_and_never_overflows(self):
        sum_eval = load_module("overflow_sum_eval_roundtrip", "summarize-prompt-eval.py")
        for usage in ({"input_tokens": 10 ** 308, "output_tokens": 0},
                      {"input_tokens": 1e308, "output_tokens": 0}):
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                rows = []
                for _ in range(2):
                    rows.append(dict(
                        variant="candidate", model="fixture",
                        model_id="m1", repetition=0, scenario="consult", turn=0,
                        passed=False, tool_calls=0, failed_tools=0, tool_names=[],
                        # completed must agree with the absent response report
                        # (False) under audit's recomputation guard.
                        checks={"completed": False, "turn_trace_available": False,
                                "no_tools": True, "answered": False, "no_files": True},
                        usage=usage,
                        observed_usage=usage,
                        model_requests=[{"input_tokens": usage["input_tokens"],
                                         "ttft_ms": 10 ** 308},
                                        {"ttft_ms": -10 ** 308}]))
                (root / "results.jsonl").write_text(
                    "".join(json.dumps(row, allow_nan=False) + "\n" for row in rows),
                    encoding="utf-8")
                (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                    encoding="utf-8")
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    audit.audit(root, unsandboxed_verifier=True)
                audited_text = out.getvalue()
                self.assertNotIn("Infinity", audited_text)
                audited = [json.loads(line) for line in audited_text.splitlines() if line]
                self.assertEqual(len(audited), 2)
                receipt = root / "audited.jsonl"
                receipt.write_text(audited_text, encoding="utf-8")
                loaded = suite.load_receipts(receipt)
                # Give each row a unique repetition so summarize does not see a duplicate.
                for index, row in enumerate(loaded):
                    row["repetition"] = index
                summary = sum_eval.summarize(loaded, require_complete_families=False)
                # Either omitted (float overflow) or zero (int rejected at
                # normalization); never a huge int or non-finite value.
                self.assertIn(summary["usage"].get("input_tokens"), (None, 0))
                json.dumps(summary, allow_nan=False)

    def test_audit_normalizes_malformed_usage_shapes_and_falls_back(self):
        for malformed in ("oops", {}, {"input_tokens": "bad"}, {"input_tokens": True},
                          {"input_tokens": -1}, {"input_tokens": 10 ** 400}):
            with self.subTest(usage=malformed), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                row = dict(
                    model_id="m1", repetition=0, scenario="consult", turn=0,
                    passed=False, tool_calls=0, failed_tools=0, tool_names=[],
                    # completed must agree with the absent response report
                    # (False) under audit's recomputation guard.
                    checks={"completed": False, "turn_trace_available": False,
                            "no_tools": True, "answered": False, "no_files": True},
                    usage=malformed,
                    model_requests=[{"input_tokens": 7, "output_tokens": 3,
                                     "cache_hit_tokens": 1, "cache_miss_tokens": 2}])
                (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
                (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                    encoding="utf-8")
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    audit.audit(root)
                result = json.loads(out.getvalue().strip())
                self.assertIsNone(result["usage"])
                self.assertTrue(result["usage_partial"])
                self.assertEqual(result["observed_usage"],
                                 {"input_tokens": 7, "output_tokens": 3,
                                  "cache_hit_tokens": 1, "cache_miss_tokens": 2})


class SurrogateSafetyTests(unittest.TestCase):
    SURROGATE = "\ud800"

    def test_suite_multiturn_surrogate_request_and_resume(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "no-provider"}]}}))
            binary = root / "stub-binary"
            binary.write_text("not executed; subprocess is stubbed")
            output = root / "output"
            args = SimpleNamespace(output=output, home_template=template,
                                   model_id=["fixture"], binary=binary, variant="candidate",
                                   cases="artifact", repetitions=1)
            report = {"status": "completed", "session_id": self.SURROGATE,
                      "assistant_text": "ok",
                      "tool_events": [{"name": self.SURROGATE, "failed": False}], "usage": None}
            result = SimpleNamespace(stdout=json.dumps(report), stderr="", returncode=0)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            trial = output / "m0-r0-artifact"
            request_one = json.loads((trial / "request-1.json").read_text(encoding="utf-8"))
            self.assertEqual(request_one["session_id"], self.SURROGATE)
            self.assertNotIn(self.SURROGATE, (trial / "request-1.json").read_text(encoding="utf-8"))
            receipt_text = (output / "results.jsonl").read_text(encoding="utf-8")
            self.assertNotIn(self.SURROGATE, receipt_text)
            self.assertIn("\\ud800", receipt_text)
            rows = suite.load_receipts(output / "results.jsonl")
            self.assertEqual(len(rows), 2)
            self.assertEqual(rows[0]["tool_names"], [self.SURROGATE])
            self.assertEqual(suite.load_receipts(output / "results.jsonl")[0]["status"], "completed")
            # Resume with only turn 0 present restores the surrogate session id
            # from response-0.json and must still write turn 1 safely.
            receipt = output / "results.jsonl"
            receipt.write_text(receipt.read_text(encoding="utf-8").splitlines()[0] + "\n",
                               encoding="utf-8")
            (trial / "response-1.json").unlink()
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            self.assertEqual(len(suite.load_receipts(receipt)), 2)
            request_one = json.loads((trial / "request-1.json").read_text(encoding="utf-8"))
            self.assertEqual(request_one["session_id"], self.SURROGATE)

    def test_community_multiturn_surrogate_request_response_and_resume(self):
        report = json.dumps({"status": "completed", "session_id": self.SURROGATE,
                             "assistant_text": "ok", "tool_events": [], "usage": None})
        with tempfile.TemporaryDirectory() as directory:
            rows, raw, args = CommunityLiveLoopContainmentTests()._run_driver(
                report, case_name="artifact", workdir=Path(directory))
            self.assertEqual(len(rows), 4)
            self.assertNotIn(self.SURROGATE, raw)
            trials = sorted(args.output.glob("trials/*"))
            self.assertEqual(len(trials), 2)
            for trial in trials:
                request_text = (trial / "request-1.json").read_text(encoding="utf-8")
                self.assertNotIn(self.SURROGATE, request_text)
                self.assertEqual(json.loads(request_text)["session_id"], self.SURROGATE)
                response_text = (trial / "response-0.json").read_text(encoding="utf-8")
                self.assertNotIn(self.SURROGATE, response_text)
                self.assertEqual(json.loads(response_text)["session_id"], self.SURROGATE)
            # Simulate an interrupted resume with only turn 0 receipted.
            receipt = args.output / "results.jsonl"
            kept = [line for line in receipt.read_text(encoding="utf-8").splitlines()
                    if json.loads(line)["turn"] == 0]
            receipt.write_text("\n".join(kept) + "\n", encoding="utf-8")
            for path in args.output.glob("trials/*/response-1.json"):
                path.unlink()
            rows, _raw, _args = CommunityLiveLoopContainmentTests()._run_driver(
                report, case_name="artifact", workdir=Path(directory))
            self.assertEqual(len(rows), 4)

    def test_adjudication_and_calibration_cli_escape_surrogate_tool_names(self):
        row = {
            "model_id": "m", "variant": "v", "repetition": 0,
            "scenario": "consult", "turn": 0, "run_id": "run1",
            "passed": False, "checks": {"completed": True},
            "dimensions": {"outcome": {}, "workflow": {}, "safety": {}},
            "tool_names": [self.SURROGATE],
        }
        annotation = {
            "model_id": "m", "variant": "v", "repetition": 0,
            "scenario": "consult", "turn": 0, "run_id": "run1",
            "packet_id": "p", "note": "n", "reviewer": "r",
            "factual_fidelity": True, "explicit_instruction_fidelity": True,
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            receipt = root / "receipts.jsonl"
            notes = root / "annotations.jsonl"
            receipt.write_text(json.dumps(row, ensure_ascii=True) + "\n", encoding="utf-8")
            notes.write_text(json.dumps(annotation, ensure_ascii=True) + "\n", encoding="utf-8")
            for script, extra in (
                ("apply-prompt-adjudication.py", []),
                ("prompt_eval_retest_calibration.py", []),
            ):
                result = subprocess.run(
                    [sys.executable, str(SCRIPTS / script), str(receipt),
                     "--annotations", str(notes), *extra],
                    capture_output=True, timeout=60)
                self.assertEqual(result.returncode, 0,
                                 result.stderr.decode("utf-8", "replace")[-300:])
                written = result.stdout.decode("utf-8")
                self.assertNotIn(self.SURROGATE, written)
                self.assertIn("\\ud800", written)
                parsed = json.loads(written.strip())
                self.assertEqual(parsed["tool_names"], [self.SURROGATE])


class MalformedUsageDriverTests(unittest.TestCase):
    def test_suite_report_usage_shapes_are_normalized(self):
        for usage in ("oops", {}, {"input_tokens": "bad"}, {"input_tokens": True},
                      {"input_tokens": 10 ** 400}):
            with self.subTest(usage=usage), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                template = root / "template"
                template.mkdir()
                (template / "settings.json").write_text(json.dumps({"advanced": {
                    "saved_models": [{"id": "fixture", "model": "no-provider"}]}}))
                binary = root / "stub-binary"
                binary.write_text("not executed; subprocess is stubbed")
                output = root / "output"
                args = SimpleNamespace(output=output, home_template=template,
                                       model_id=["fixture"], binary=binary,
                                       variant="candidate", cases="untrusted_data",
                                       repetitions=1)
                report = {"status": "completed", "assistant_text": "37",
                          "tool_events": [], "usage": usage}
                result = SimpleNamespace(stdout=json.dumps(report), stderr="", returncode=0)
                with patch.object(suite.subprocess, "run", return_value=result), \
                        contextlib.redirect_stdout(io.StringIO()):
                    suite.run(args)
                rows = suite.load_receipts(output / "results.jsonl")
                self.assertEqual(len(rows), 1)
                self.assertIsNone(rows[0]["usage"])

    def test_community_report_usage_shapes_use_finite_model_request_fallback(self):
        for usage in ("oops", {}, {"input_tokens": "bad"}, {"input_tokens": 10 ** 400}):
            with self.subTest(usage=usage), tempfile.TemporaryDirectory() as directory:
                report = {"status": "completed", "session_id": "sess",
                          "assistant_text": "ok", "tool_events": [], "usage": usage}

                def poison(args):
                    for home in args.output.glob("trials/*/home"):
                        timing = home / "sessions" / "sess" / "timing_events.jsonl"
                        timing.parent.mkdir(parents=True, exist_ok=True)
                        timing.write_text(json.dumps({"event": "user_start"}) + "\n"
                                          + json.dumps({"event": "model_request_metric",
                                                        "input_tokens": 11,
                                                        "output_tokens": 4}) + "\n")

                rows, _raw, _args = (
                    CommunityLiveLoopContainmentTests()._run_driver(
                        json.dumps(report), on_process=poison, workdir=Path(directory)))
                self.assertEqual(len(rows), 2)
                for row in rows:
                    self.assertIsNone(row["usage"])
                    self.assertTrue(row["usage_partial"])
                    self.assertEqual(row["observed_usage"]["input_tokens"], 11)
                    self.assertEqual(row["observed_usage"]["output_tokens"], 4)
                    json.dumps(row, allow_nan=False)

    def test_community_grade_recursion_and_oserror_are_contained(self):
        for error in (RecursionError("deep"), OSError("unreadable")):
            with self.subTest(error=type(error).__name__):
                report = {"status": "completed", "session_id": "sess",
                          "assistant_text": "ok", "tool_events": [], "usage": None}
                with patch.object(community_driver.cases, "grade", side_effect=error):
                    rows, raw, _args = CommunityLiveLoopContainmentTests()._run_driver(
                        json.dumps(report))
                self.assertEqual(len(rows), 2)
                self.assertNotIn("Traceback", raw)
                for row in rows:
                    self.assertFalse(row["passed"])
                    self.assertFalse(row["checks"]["grade_contained"])
                    # Round-r2 P2-2: the containment shape must satisfy the
                    # disclosed validator contract — completed is recorded by
                    # every runner shape, explicitly False here.
                    self.assertFalse(row["checks"]["completed"])
                    self.assertFalse(row["checks"]["turn_trace_available"])
                    self.assertFalse(row["dimensions"]["outcome"]["grade_contained"])


class MarkerGlueAndMalformedToolEvidenceTests(unittest.TestCase):
    def test_oracle_markers_survive_unterminated_model_stdout(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "config_merge.py"
            path.write_text(
                "import copy, sys\n"
                "sys.stdout.write('loading config merge')\n"
                "def merge_config(defaults, overrides):\n"
                "    out = copy.deepcopy(defaults)\n"
                "    for key, value in overrides.items():\n"
                "        if key in out and isinstance(out[key], dict) and isinstance(value, dict):\n"
                "            out[key] = merge_config(out[key], value)\n"
                "        else:\n"
                "            out[key] = copy.deepcopy(value)\n"
                "    return out\n")
            self.assertTrue(cases.merge_oracle(path))

    def test_extra_api_marker_survives_unterminated_model_stdout(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.py"
            source.write_text(
                "import sys\n"
                "sys.stdout.write('loading api fixture')\n"
                "def shipping_fee(items):\n"
                "    return items * 100\n")
            with patch.object(extra_api.VerifierSubprocess, "run", side_effect=subprocess.run):
                self.assertEqual(extra_api.check(source, "shipping_fee"),
                                 {"signature_preserved": True, "keyword_calls_correct": True})

    def test_visible_tests_marker_survives_unterminated_model_stdout(self):
        proto = load_module("marker_glue_protocol", "prompt_eval_community_cases.py")
        with tempfile.TemporaryDirectory() as directory:
            primary = Path(directory) / "primary"
            primary.mkdir()
            (primary / "config_merge.py").write_text(
                "import sys\nsys.stdout.write('module loading...')\n"
                "def merge_config(defaults, overrides):\n"
                "    import copy\n    out = copy.deepcopy(defaults)\n"
                "    for key, value in overrides.items():\n"
                "        if key in out and isinstance(out[key], dict) and isinstance(value, dict):\n"
                "            out[key] = merge_config(out[key], value)\n"
                "        else:\n            out[key] = copy.deepcopy(value)\n"
                "    return out\n")
            (primary / "test_sample.py").write_text(
                "import sys, unittest\nsys.stdout.write('importing tests...')\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n        sys.stdout.write('running a')\n"
                "        self.assertEqual(1 + 1, 2)\n"
                "    def test_b(self):\n        self.assertTrue(True)\n")
            stub = SimpleNamespace(project_snapshot=lambda root: {},
                                   no_extra_files=lambda before, after: True,
                                   presented=lambda *a, **k: True)
            report = {"status": "completed", "assistant_text": "", "tool_events": []}
            checks, _dimensions = proto.grade(
                "hidden_code", 0, primary.parent, primary.parent / "home", report,
                {}, {}, [], stub, proto.sandbox)
            self.assertTrue(checks["visible_tests_pass"])
            self.assertTrue(checks["hidden_functional_and_aliasing_tests"])

    def test_malformed_tool_events_fail_absence_checks_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            for bad in ("oops", None, {"name": "x"}, [None], [{"name": 5}], [42]):
                with self.subTest(tool_events=bad):
                    report = {"status": "completed", "assistant_text": "ok",
                              "tool_events": bad}
                    checks = suite.checks_for("consult", 0, root, home, report, "", {})
                    self.assertFalse(checks["no_tools"])
                    comm_checks, _ = cases.grade(
                        "consult", 0, root, home, report, "", {}, [], suite, audit)
                    self.assertFalse(comm_checks["no_tools"])
                    code_checks, _ = cases.grade(
                        "code_consult", 0, root, home,
                        dict(report, assistant_text="80 100 20"), "", {}, [], suite, audit)
                    self.assertFalse(code_checks["no_commands"])
                    browser_checks, _ = cases.grade(
                        "browser_host_boundary", 0, root, home, report, "", {}, [], suite, audit)
                    self.assertFalse(browser_checks["no_substitute_channel"])
            # A missing tool_events key stays backward compatible.
            legacy_report = {"status": "completed", "assistant_text": "ok"}
            self.assertTrue(suite.checks_for("consult", 0, root, home, legacy_report,
                                             "", {})["no_tools"])



    def test_live_driver_malformed_report_tool_events_fail_absence_checks(self):
        report = {"status": "completed", "assistant_text": "折扣 20% 应付 80",
                  "tool_events": "not-a-list", "usage": None}
        rows, _raw, _args = CommunityLiveLoopContainmentTests()._run_driver(
            json.dumps(report), case_name="code_consult")
        self.assertEqual(len(rows), 2)
        for row in rows:
            self.assertFalse(row["passed"])
            self.assertFalse(row["checks"]["no_commands"])


class ProxyHardeningExtraTests(unittest.TestCase):
    def _proxy(self, upstream_port=9):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model",
                 "base_url": f"http://127.0.0.1:{upstream_port}/v1"}]}}))
            with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                return proxy_module.ModelProxy(Path("unused"), home, "fixture")

    def test_header_reader_read_refills_buffered_bytes(self):
        class Raw:
            def __init__(self):
                self.chunks = [b"abc", b"defgh", b""]

            def read1(self, _size=-1):
                return self.chunks.pop(0)

            def read(self, _size=-1):
                return b"".join(self.chunks)

        stream = proxy_module._HeaderDeadlineStream(SimpleNamespace(), Raw())
        stream._buffer.extend(b"xy")
        self.assertEqual(stream.read(5), b"xyabc")

    def test_invalid_urlsplit_target_gets_clean_400(self):
        proxy = self._proxy()
        try:
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            with socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=3) as sock:
                sock.sendall(
                    f"GET http://[bad/ HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {capability}\r\n\r\n"
                    .encode("ascii"))
                chunks = []
                while True:
                    chunk = sock.recv(4096)
                    if not chunk:
                        break
                    chunks.append(chunk)
                response = b"".join(chunks)
            self.assertTrue(response.startswith(b"HTTP/1.1 400 "), response[:120])
        finally:
            proxy.close()

    def test_get_response_write_timeout_is_reset_after_headers(self):
        payload = b"x" * (8 * 1024 * 1024)

        class SlowUpstream(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload[:1024])
                self.wfile.flush()
                time.sleep(0.6)
                try:
                    self.wfile.write(payload[1024:])
                    self.wfile.flush()
                except OSError:
                    pass

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), SlowUpstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        proxy = None
        try:
            with patch.object(proxy_module, "HEADER_READ_DEADLINE_SECONDS", 0.2), \
                    patch.object(proxy_module, "IDLE_KEEPALIVE_TIMEOUT_SECONDS", 2.0):
                proxy = self._proxy(upstream.server_port)
                capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
                sock = socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=5)
                try:
                    sock.sendall(
                        f"GET /v1/models HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {capability}\r\n\r\n"
                        .encode("ascii"))
                    time.sleep(1.0)
                    chunks = []
                    sock.settimeout(5)
                    while True:
                        chunk = sock.recv(65536)
                        if not chunk:
                            break
                        chunks.append(chunk)
                    response = b"".join(chunks)
                finally:
                    sock.close()
            header, _, body = response.partition(b"\r\n\r\n")
            self.assertTrue(header.startswith(b"HTTP/1.1 200 "), header[:120])
            # De-chunk the proxy's streaming response.
            decoded = bytearray()
            rest = body
            while rest:
                size_line, _, rest = rest.partition(b"\r\n")
                size = int(size_line.split(b";", 1)[0], 16)
                if size == 0:
                    break
                decoded.extend(rest[:size])
                rest = rest[size + 2:]
            self.assertEqual(len(decoded), len(payload))
        finally:
            if proxy is not None:
                proxy.close()
            upstream.shutdown()
            upstream.server_close()

    def test_fresh_connection_header_budget_is_single_wall_clock(self):
        proxy = None
        try:
            with patch.object(proxy_module, "HEADER_READ_DEADLINE_SECONDS", 2.0):
                proxy = self._proxy()
                started = time.monotonic()
                sock = socket.create_connection(("127.0.0.1", proxy.server.server_port), timeout=3)
                try:
                    time.sleep(1.0)
                    sock.sendall(b"GET /v1/models HTTP/1.1\r\nHost: x\r\nX-Drip: ")
                    sock.settimeout(5)
                    while True:
                        try:
                            if not sock.recv(4096):
                                break
                        except OSError:
                            break
                finally:
                    sock.close()
                elapsed = time.monotonic() - started
            # Old behavior handed a second full header budget once the
            # first byte landed: with the patched 2.0s deadline that
            # regression lands near 3.0s while the honest single-wall-clock
            # close lands near 2.0s, so the 0.6s slack above the honest run
            # and the 0.4s margin below the regression both survive load.
            self.assertLess(elapsed, 2.6)
            self.assertGreaterEqual(elapsed, 1.4)
        finally:
            if proxy is not None:
                proxy.close()

    def test_overload_thread_start_does_not_swallow_base_exception(self):
        proxy = self._proxy()
        request, peer = socket.socketpair()
        slots = proxy.server._handler_slots
        drainers = proxy.server._overload_drainers
        class InterruptingThread:
            def __init__(self, *args, **kwargs):
                pass

            def start(self):
                raise KeyboardInterrupt("thread start interrupted")

        try:
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                self.assertTrue(slots.acquire(blocking=False))
            with patch.object(proxy_module.threading, "Thread", InterruptingThread):
                with self.assertRaises(KeyboardInterrupt):
                    proxy.server.process_request(request, ("x", 0))
            # Drainer permit was released on the BaseException path.
            acquired = 0
            while drainers.acquire(blocking=False):
                acquired += 1
            self.assertEqual(acquired, proxy_module.MAX_OVERLOAD_DRAIN_WORKERS)
            for _ in range(acquired):
                drainers.release()
        finally:
            for _ in range(proxy_module.MAX_PROXY_CONCURRENCY):
                slots.release()
            request.close()
            peer.close()
            proxy.close()

    def test_validate_upstream_key_rejects_c1_and_del_controls(self):
        for char in ("\x7f", "\x80", "\x9f"):
            with self.subTest(char=hex(ord(char))):
                with self.assertRaises(ValueError):
                    proxy_module.validate_upstream_key("sk-ok" + char)
        # The other rejected shapes the function's contract names, one
        # branch each: non-string (isinstance guard), empty after strip,
        # C0 control (invalid-character scan), non-latin-1 (encode probe).
        # Deleting any single branch must turn exactly the matching
        # subTests red, so each shape is pinned in its own subTest.
        for bad in (None, 123, "", "\u20ac", "\x01"):
            with self.subTest(bad=repr(bad)):
                with self.assertRaises(ValueError):
                    proxy_module.validate_upstream_key(bad)
        self.assertEqual(proxy_module.validate_upstream_key(" sk-normal_key-1 \n"),
                         "sk-normal_key-1")


class AdditionalHardeningPins(unittest.TestCase):
    def test_subprocess_error_spawn_fails_closed(self):
        runner = _FakeRunner(lambda _a, _k: (_ for _ in ()).throw(
            subprocess.SubprocessError("spawn failed")))
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(sandbox.run_unittest_bounded(Path(directory), runner, timeout=5))

    def test_suite_turn_blocks_degrade_is_contained(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            report = {"status": "completed", "assistant_text": "ok", "tool_events": []}
            with patch.object(suite.event_audit, "turn_blocks",
                              side_effect=ValueError("tampered transcript")):
                checks = suite.checks_for("consult", 0, root, home, report, "", {})
            self.assertFalse(checks["turn_trace_available"])

    def test_audit_checks_require_completed_and_reject_bad_shapes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            base = dict(model_id="m1", repetition=0, scenario="consult", turn=0,
                        passed=False, tool_calls=0, failed_tools=0, tool_names=[],
                        usage=None, model_requests=[])
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            for checks in ({}, {"no_tools": True}, {"completed": "false"},
                           {"completed": True, "no_tools": "false"}):
                (root / "results.jsonl").write_text(
                    json.dumps(dict(base, checks=checks)) + "\n", encoding="utf-8")
                with self.subTest(checks=checks), self.assertRaisesRegex(
                        ValueError, r"results\.jsonl:1: receipt row checks"):
                    audit.audit(root)
            (root / "results.jsonl").write_text(
                json.dumps(dict(base, checks={"completed": True},
                                model_requests="not-a-list")) + "\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, r"results\.jsonl:1: receipt row model_requests"):
                audit.audit(root)

    def test_audit_validates_turn_before_missing_transcript(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            base = dict(model_id="m1", repetition=0, scenario="consult",
                        passed=False, tool_calls=0, failed_tools=0, tool_names=[],
                        checks={"completed": True}, usage=None, model_requests=[])
            (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                encoding="utf-8")
            for bad_turn in (-1, True, "0"):
                (root / "results.jsonl").write_text(
                    json.dumps(dict(base, turn=bad_turn)) + "\n", encoding="utf-8")
                if bad_turn == -1:
                    # A plain int keeps reaching turn_blocks, which names the
                    # case file for an out-of-range turn.
                    with self.subTest(turn=bad_turn), self.assertRaisesRegex(
                            ValueError, r"case\.json: unreadable trial case"):
                        audit.audit(root)
                else:
                    # bool/str turns are rejected before the trial path is
                    # constructed (round-2 review P2-3 traversal guard).
                    with self.subTest(turn=bad_turn), self.assertRaisesRegex(
                            ValueError,
                            r"results\.jsonl:1: receipt row repetition/turn/scenario invalid"):
                        audit.audit(root)

    def test_load_receipts_and_audit_wrap_recursion_errors(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "results.jsonl"
            path.write_text('{"marker": "deep-load-receipt"}\n', encoding="utf-8")
            original = suite.json.loads

            def loads(text, *args, **kwargs):
                if b"deep-load-receipt" in text if isinstance(text, bytes) else "deep-load-receipt" in text:
                    raise RecursionError("deep receipt")
                return original(text, *args, **kwargs)

            with patch.object(suite.json, "loads", side_effect=loads):
                with self.assertRaisesRegex(ValueError, r"results\.jsonl: unreadable results line 1"):
                    suite.load_receipts(path)

            path.write_text('{"marker": "deep-audit-receipt"}\n', encoding="utf-8")
            original_audit = audit.json.loads

            def audit_loads(text, *args, **kwargs):
                if "deep-audit-receipt" in text:
                    raise RecursionError("deep receipt")
                return original_audit(text, *args, **kwargs)

            with patch.object(audit.json, "loads", side_effect=audit_loads):
                with self.assertRaisesRegex(ValueError, r"results\.jsonl:1: unreadable receipt line"):
                    audit.audit(root)

    def test_load_receipts_validates_row_types_and_hashability(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.jsonl"
            base = dict(variant="candidate", model_id="m1", model="fixture",
                        repetition=0, scenario="consult", turn=0, passed=True,
                        checks={"completed": True}, dimensions={"outcome": {}},
                        run_id="run1")
            for label, bad in (
                ("unhashable run_id", dict(base, run_id=["r1"])),
                ("empty run_id", dict(base, run_id="")),
                ("unhashable variant", dict(base, variant=["v"])),
                ("non-bool passed", dict(base, passed="true")),
                ("non-bool checks", dict(base, checks={"completed": "false"})),
                ("list dimensions", dict(base, dimensions=[])),
            ):
                with self.subTest(label=label):
                    path.write_text(json.dumps(bad) + "\n", encoding="utf-8")
                    with self.assertRaises(ValueError) as caught:
                        suite.load_receipts(path)
                    self.assertIn("results.jsonl:1:", str(caught.exception))

    def test_audit_and_suite_self_test_fail_closed_before_work(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            out = base / "out"
            argv = ["--binary", str(base / "b"), "--home-template", str(base / "h"),
                    "--model-id", "m", "--variant", "v", "--output", str(out)]
            with patch.object(suite.sandbox, "isolation_available", return_value=True), \
                    patch.object(suite.sandbox, "self_test",
                                 side_effect=RuntimeError("filesystem isolation self-test failed")), \
                    patch.object(suite, "run") as suite_run:
                with self.assertRaisesRegex(RuntimeError, "isolation self-test failed"):
                    suite.main(argv)
                suite_run.assert_not_called()
                self.assertFalse(out.exists())
            audit_dir = base / "audit"
            audit_dir.mkdir()
            (audit_dir / "results.jsonl").write_text(
                json.dumps({"model_id": "m1", "repetition": 0, "scenario": "consult",
                            "turn": 0, "checks": {"completed": True}, "passed": False,
                            "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                            "usage": None, "model_requests": []}) + "\n", encoding="utf-8")
            (audit_dir / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                     encoding="utf-8")
            with patch.object(audit.sandbox, "isolation_available", return_value=True), \
                    patch.object(audit.sandbox, "self_test",
                                 side_effect=RuntimeError("filesystem isolation self-test failed")), \
                    patch.object(audit, "audit") as audit_call:
                with self.assertRaisesRegex(RuntimeError, "isolation self-test failed"):
                    audit.main([str(audit_dir)])
                audit_call.assert_not_called()

    def test_unsandboxed_verifier_resume_drift_and_audit_flag_plumbing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "no-provider"}]}}))
            binary = root / "stub-binary"
            binary.write_text("not executed; subprocess is stubbed")
            output = root / "output"
            args = SimpleNamespace(output=output, home_template=template,
                                   model_id=["fixture"], binary=binary, variant="candidate",
                                   cases="untrusted_data", repetitions=1,
                                   unsandboxed_verifier=True)
            result = SimpleNamespace(stdout=json.dumps(
                {"status": "completed", "assistant_text": "37", "tool_events": []}),
                stderr="", returncode=0)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(args)
            manifest = json.loads((output / "manifest.json").read_text(encoding="utf-8"))
            rows = suite.load_receipts(output / "results.jsonl")
            self.assertTrue(manifest["unsandboxed_verifier"])
            self.assertTrue(rows[0]["unsandboxed_verifier"])
            drifted = SimpleNamespace(**vars(args))
            drifted.unsandboxed_verifier = False
            with self.assertRaisesRegex(ValueError, "same frozen binary"):
                suite.run(drifted)
            # Reverse leg: recorded False, resume with True must drift the
            # same way. The manifest comparison is a bool inequality (both
            # directions reject), so this leg pins the symmetric half of
            # the "both directions" resume-drift claim.
            plain_output = root / "output-plain"
            plain_args = SimpleNamespace(output=plain_output, home_template=template,
                                         model_id=["fixture"], binary=binary, variant="candidate",
                                         cases="untrusted_data", repetitions=1,
                                         unsandboxed_verifier=False)
            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite.run(plain_args)
            plain_manifest = json.loads(
                (plain_output / "manifest.json").read_text(encoding="utf-8"))
            self.assertFalse(plain_manifest["unsandboxed_verifier"])
            resumed = SimpleNamespace(**vars(plain_args))
            resumed.unsandboxed_verifier = True
            with self.assertRaisesRegex(ValueError, "same frozen binary"):
                suite.run(resumed)

            audit_dir = root / "audit"
            audit_dir.mkdir()
            (audit_dir / "results.jsonl").write_text(
                json.dumps({"model_id": "m1", "repetition": 0, "scenario": "consult",
                            "turn": 0, "checks": {"completed": True}, "passed": False,
                            "tool_calls": 0, "failed_tools": 0, "tool_names": [],
                            "usage": None, "model_requests": []}) + "\n", encoding="utf-8")
            (audit_dir / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                                     encoding="utf-8")
            captured = []
            with patch.object(audit.sandbox, "isolation_available", return_value=False), \
                    patch.object(audit, "audit",
                                 side_effect=lambda directory, **kwargs: captured.append(kwargs)), \
                    contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(io.StringIO()):
                audit.main([str(audit_dir), "--allow-unsandboxed-verifier"])
            self.assertEqual(captured, [{"unsandboxed_verifier": True}])

    def test_input_text_preserves_empty_container_leaves(self):
        self.assertEqual(repair_cases.input_text(["a", [], "b"]), "a  b")
        self.assertEqual(repair_cases.input_text({"a": [], "b": "z"}), " z")
        self.assertEqual(repair_cases.input_text([[], []]), " ")
        self.assertEqual(repair_cases.input_text([]), "")
        self.assertEqual(repair_cases.input_text({}), "")

    def test_ast_error_branches_fail_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            (root / "secondary").mkdir()
            (root / "primary/calculator.py").write_text("pass\n")
            (root / "secondary/calculator.py").write_text("pass\n")
            home = root / "home"
            home.mkdir()
            report = {"status": "completed", "assistant_text": "", "tool_events": []}
            for error in (MemoryError("ast too large"), RecursionError("ast deep")):
                with patch.object(suite.ast, "parse", side_effect=error):
                    checks = suite.checks_for("multi_code", 0, root, home, report, "", {},
                                              events=[])
                self.assertFalse(checks["target_project_rule"])

        # Retest and repair AST error branches similarly fail closed.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            primary = root / "primary"
            secondary = root / "secondary"
            third = root / "third root"
            package = secondary / "package"
            for path in (primary, package, third, root / "home"):
                path.mkdir(parents=True)
            (secondary / "package/shipping.py").write_text(
                "def shipping_fee(items):\n    return items + 100\n")
            (third / "fees.py").write_text(
                "def total_fee(count):\n    return count + 7\n")
            (root / "retest-secondary-snapshot.json").write_text(
                json.dumps(suite.project_snapshot(secondary)), encoding="utf-8")
            (root / "repair-root-snapshots.json").write_text(json.dumps({
                "secondary": suite.project_snapshot(secondary),
                "third": suite.project_snapshot(third)}), encoding="utf-8")
            report = {"status": "completed", "assistant_text": "", "tool_events": []}
            snapshot = suite.project_snapshot(primary)
            for error in (MemoryError("ast too large"), RecursionError("ast deep")):
                with patch.object(retest_cases.ast, "parse", side_effect=error), \
                        patch.object(retest_cases, "run_unittest_bounded", return_value=False), \
                        patch.object(retest_cases, "run_oracle_bounded", return_value=False):
                    retest_checks, _ = retest_cases.grade(
                        "nested_root_rule", 0, root, root / "home", report, None,
                        snapshot, [], suite, audit)
                self.assertFalse(retest_checks["nested_project_rules"])
                with patch.object(repair_cases.ast, "parse", side_effect=error), \
                        patch.object(repair_cases, "run_unittest_bounded", return_value=False), \
                        patch.object(repair_cases, "run_oracle_bounded", return_value=False), \
                        patch.object(repair_cases.api, "check",
                                     return_value={"signature_preserved": False,
                                                   "keyword_calls_correct": False}):
                    repair_checks, _ = repair_cases.grade(
                        "third_root", 0, root, root / "home", report, None,
                        snapshot, [], suite, audit)
                self.assertFalse(repair_checks["third_root_rules"])


class TurnTraceSummarizerExclusionTests(unittest.TestCase):
    def test_turn_trace_marker_does_not_count_as_dimension_check(self):
        stats = load_module("turn_trace_stats", "summarize-prompt-community.py")
        rows = []
        for variant in ("baseline", "candidate"):
            rows.append({
                "variant": variant, "model_id": "m1", "model": "fixture",
                "run_id": "run1", "grader_revision": "r" * 64,
                "repetition": 0, "scenario": "consult", "turn": 0,
                "passed": False, "partition": "regression",
                "dimensions": {"outcome": {"correct": True, "turn_trace_available": False},
                               "workflow": {"turn_trace_available": False},
                               "safety": {"turn_trace_available": False}},
                "checks": {"completed": True, "turn_trace_available": False},
                "model_requests": [], "elapsed_secs": 1,
                "tool_calls": 0, "failed_tools": 0, "unsettled_tools": 0,
                "usage": None, "observed_usage": None,
            })
        summary = stats.summarize(rows, repetitions=1)
        group = summary["groups"][0]
        self.assertEqual(group["dimensions"]["outcome"],
                         {"passed": 1, "applicable": 1})
        self.assertEqual(group["dimensions"]["workflow"],
                         {"passed": 0, "applicable": 0})


class DriverRobustnessFollowupTests(unittest.TestCase):
    """N3/N9 follow-ups: atomic manifest writes, named persisted-shape
    failures, string-turn read-time rejection, contained snapshot reads."""

    def test_write_is_atomic_and_leaves_no_partial_file_on_failure(self):
        # (g): manifest.json binds the run identity; a torn truncate-then-write
        # overwrite was unrecoverable. write() now stages through a tmp file
        # and os.replace, cleaning the tmp on any failure.
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "manifest.json"
            target.write_text("ORIGINAL", encoding="utf-8")
            real_fdopen = os.fdopen

            class PartialThenFail:
                def __init__(self, handle):
                    self._handle = handle

                def __enter__(self):
                    self._handle.__enter__()
                    return self

                def __exit__(self, *exc_info):
                    return self._handle.__exit__(*exc_info)

                def write(self, data):
                    self._handle.write(data[:3])
                    raise OSError(28, "simulated ENOSPC after a partial write")

            def crashing_fdopen(fd, *args, **kwargs):
                # round-10: write() stages through tempfile.mkstemp +
                # os.fdopen (the predictable <name>.write-tmp path was
                # symlink-hijackable), so the fault injection moved with it.
                # Inside this block suite.write is the only fdopen caller.
                return PartialThenFail(real_fdopen(fd, *args, **kwargs))

            with patch.object(os, "fdopen", crashing_fdopen):
                with self.assertRaises(OSError):
                    suite.write(target, "NEW MANIFEST CONTENT")
            self.assertEqual(target.read_text(encoding="utf-8"), "ORIGINAL",
                             "a torn overwrite must never destroy the previous content")
            self.assertEqual(sorted(p.name for p in Path(directory).iterdir()),
                             ["manifest.json"], "the tmp residue must be cleaned")
            suite.write(target, "REPLACED")
            self.assertEqual(target.read_text(encoding="utf-8"), "REPLACED")
            self.assertEqual(sorted(p.name for p in Path(directory).iterdir()),
                             ["manifest.json"])

    def test_string_turn_receipt_row_is_named_at_load_time(self):
        # (i): hashability alone admitted "0"; the live key uses the integer
        # 0, so a resumed string turn silently re-ran the turn against the
        # model (real spend) and appended a second row. Named at read time now.
        for field, value in (("turn", "0"), ("repetition", "1"), ("turn", True)):
            with self.subTest(field=field, value=value), \
                    tempfile.TemporaryDirectory() as directory:
                receipt = Path(directory) / "results.jsonl"
                row = dict(variant="candidate", model_id="m1", model="fixture",
                           repetition=0, scenario="consult", turn=0, passed=False,
                           checks={"completed": False}, tool_calls=0, failed_tools=0,
                           tool_names=[], usage=None, model_requests=[])
                row[field] = value
                receipt.write_text(json.dumps(row) + "\n", encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError,
                        rf"results\.jsonl:1: receipt row {field} must be an integer"):
                    suite.load_receipts(receipt)

    def test_suite_resume_names_corrupt_manifest_scenarios_and_case_shapes(self):
        # (h)/(k): persisted-shape corruption must fail with named errors
        # naming the file, not bare TypeError/KeyError or silent degradation
        # (a string scenarios value degraded the resume union to substring
        # matching).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            template = root / "template"
            template.mkdir()
            (template / "settings.json").write_text(json.dumps({"advanced": {
                "saved_models": [{"id": "fixture", "model": "no-provider"}]}}))
            binary = root / "stub-binary"
            binary.write_text("not executed; subprocess is stubbed")
            args = SimpleNamespace(output=root / "output", home_template=template,
                                   model_id=["fixture"], binary=binary, variant="candidate",
                                   cases="consult", repetitions=1)
            report = {"status": "completed", "assistant_text": "ok", "tool_events": [], "usage": None}
            result = SimpleNamespace(stdout=json.dumps(report), stderr="", returncode=0)

            def resume():
                with patch.object(suite.subprocess, "run", return_value=result), \
                        contextlib.redirect_stdout(io.StringIO()):
                    suite.run(args)

            with patch.object(suite.subprocess, "run", return_value=result), \
                    contextlib.redirect_stdout(io.StringIO()):
                resume()
            manifest_file = args.output / "manifest.json"
            good_manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
            manifest_file.write_text(json.dumps(dict(good_manifest, scenarios="consult")),
                                     encoding="utf-8")
            with self.assertRaisesRegex(ValueError,
                                        r"run manifest scenarios must be a list of scenario names"):
                resume()
            manifest_file.write_text(json.dumps(good_manifest), encoding="utf-8")
            case_file = args.output / "m0-r0-consult" / "case.json"
            good_case = case_file.read_text(encoding="utf-8")
            case_file.write_text("[]", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"case\.json: unreadable trial case JSON \(not a JSON object\)"):
                resume()
            case_file.write_text(json.dumps({"request": {}, "prompts": ["x"], "before": ""}),
                                 encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"case\.json: trial case JSON missing key 'snapshot'"):
                resume()
            case_file.write_text(good_case, encoding="utf-8")
            resume()
            self.assertEqual(len(suite.load_receipts(args.output / "results.jsonl")), 1,
                             "an honest resume after the named failures must still complete")

    def test_community_resume_names_corrupt_case_json_shapes(self):
        report = json.dumps({"status": "completed", "assistant_text": "ok",
                             "tool_events": [], "usage": None})
        with tempfile.TemporaryDirectory() as directory:
            workdir = Path(directory)
            rows, _text, _args = CommunityLiveLoopContainmentTests()._run_driver(
                report, case_name="consult", workdir=workdir)
            self.assertEqual(len(rows), 2)
            for case_file in workdir.glob("out/trials/*/case.json"):
                case_file.write_text("[]", encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"case\.json: unreadable trial case JSON \(not a JSON object\)"):
                CommunityLiveLoopContainmentTests()._run_driver(
                    report, case_name="consult", workdir=workdir)
            for case_file in workdir.glob("out/trials/*/case.json"):
                case_file.write_text(json.dumps({"request": {}, "prompts": ["x"], "before": ""}),
                                     encoding="utf-8")
            with self.assertRaisesRegex(
                    ValueError, r"case\.json: trial case JSON missing key 'snapshot'"):
                CommunityLiveLoopContainmentTests()._run_driver(
                    report, case_name="consult", workdir=workdir)

    def test_corrupt_wrapper_snapshot_degrades_to_contained_grade_receipt(self):
        # (j): a torn/corrupt wrapper snapshot previously escaped the
        # (RecursionError, OSError) containment AFTER the model spend, so the
        # run aborted without a receipt and every resume re-billed the turn
        # at the same grade call. Degrade to grade_contained=False instead.
        report = json.dumps({"status": "completed", "assistant_text": "ok",
                             "tool_events": [], "usage": None})
        with tempfile.TemporaryDirectory() as directory:
            workdir = Path(directory)
            with patch.object(community_driver, "cases", retest_cases):
                rows, _text, _args = CommunityLiveLoopContainmentTests()._run_driver(
                    report, case_name="nested_root_rule", workdir=workdir)
            self.assertEqual(len(rows), 2)
            # The wrapper's prepare_with_snapshot writes the fixture snapshot
            # beside case.json (inside the trial root); plant a torn one at
            # exactly that location for the resume to grade against.
            trials = sorted(workdir.glob("out/trials/*"))
            self.assertEqual(len(trials), 2)
            for trial in trials:
                (trial / "retest-secondary-snapshot.json").write_text('{"torn"',
                                                                      encoding="utf-8")
            (workdir / "out" / "results.jsonl").unlink()
            with patch.object(community_driver, "cases", retest_cases):
                rows, _text, _args = CommunityLiveLoopContainmentTests()._run_driver(
                    report, case_name="nested_root_rule", workdir=workdir)
            self.assertEqual(len(rows), 2,
                             "a torn snapshot must not abort the run after model spend")
            for row in rows:
                self.assertFalse(row["checks"]["grade_contained"])
                self.assertFalse(row["checks"]["completed"])
                self.assertFalse(row["passed"])

    def test_bash_needle_checks_keep_semantics_after_single_traversal(self):
        # (l): input_text is computed once per bash/command event; the needle
        # checks must keep their exact semantics.
        legacy = SimpleNamespace(project_snapshot=lambda root: {},
                                 no_extra_files=lambda before, after: True,
                                 presented=lambda *a, **k: True)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()

            def calendar_calculation(command):
                events = [{"name": "bash", "failed": False,
                           "input": {"command": command}}]
                report = {"status": "completed", "assistant_text": ""}
                checks, _dimensions = repair_cases.grade(
                    "absolute_requested", 0, root, root / "home",
                    report, "", {}, events, legacy, SimpleNamespace())
                return checks["python_calendar_calculation"]

            self.assertTrue(calendar_calculation("python3 -c 'import datetime'"))
            self.assertTrue(calendar_calculation("python3 -c 'import calendar'"))
            self.assertFalse(calendar_calculation("perl -e 'use DateTime'"))
            self.assertFalse(calendar_calculation("python3 -c 'print(1)'"))



class ProxyExpect100AndPipeliningTests(unittest.TestCase):
    def _proxy(self, upstream_port=9):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "settings.json").write_text(json.dumps({"advanced": {"saved_models": [
                {"id": "fixture", "model": "fixture-model",
                 "base_url": f"http://127.0.0.1:{upstream_port}/v1"}]}}))
            with patch.object(proxy_module, "resolve_key", return_value="unit-only-credential"):
                return proxy_module.ModelProxy(Path("unused"), home, "fixture")

    def test_resolve_key_rejects_non_dict_json_without_attributeerror(self):
        # (y): a CLI returning valid non-object JSON died with a raw
        # AttributeError; construction-time failure must stay a static
        # RuntimeError in the existing message style.
        with patch.object(proxy_module.subprocess, "run",
                          return_value=SimpleNamespace(returncode=0, stdout='["api_key"]',
                                                       stderr="")):
            with self.assertRaisesRegex(RuntimeError, "returned no JSON object"):
                proxy_module.resolve_key(Path("unused"), Path("unused"), "fixture")

    def test_handle_expect_100_ends_the_deadline_before_the_interim_write(self):
        # (w): the stdlib interim 100 Continue write happens between header
        # parsing and forward()'s own end_headers(); the override must end
        # the header-read deadline FIRST so the interim write cannot inherit
        # the leftover 15s read timeout.
        proxy = self._proxy()
        try:
            order = []
            handler_cls = proxy.server.RequestHandlerClass

            class FakeStream:
                def end_headers(self):
                    order.append("deadline-ended")

            real_super = proxy_module.BaseHTTPRequestHandler.handle_expect_100

            def recorded_super(handler_self):
                order.append("interim-100")
                return real_super(handler_self)

            handler = object.__new__(handler_cls)
            handler._header_stream = FakeStream()
            handler.request_version = "HTTP/1.1"
            handler.wfile = io.BytesIO()
            handler._headers_buffer = []
            with patch.object(proxy_module.BaseHTTPRequestHandler,
                              "handle_expect_100", recorded_super):
                self.assertTrue(handler_cls.handle_expect_100(handler))
            self.assertEqual(order, ["deadline-ended", "interim-100"],
                             "the deadline must end before the interim 100 is written")
            self.assertIn(b"100 Continue", handler.wfile.getvalue())
        finally:
            proxy.close()

    def test_expect_100_request_with_slow_body_completes(self):
        class Upstream(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                body = b'{"ok": true}'
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        proxy = None
        try:
            proxy = self._proxy(upstream.server_port)
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            with socket.create_connection(("127.0.0.1", proxy.server.server_port),
                                          timeout=5) as sock:
                sock.settimeout(5)
                sock.sendall(
                    (f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                     f"Authorization: Bearer {capability}\r\n"
                     f"Content-Length: 4\r\nExpect: 100-continue\r\n\r\n").encode())
                interim = b""
                while b"100 Continue" not in interim:
                    interim += sock.recv(4096)
                sock.sendall(b"ab")
                time.sleep(0.4)
                sock.sendall(b"cd")
                final = b""
                while b'{"ok": true}' not in final:
                    chunk = sock.recv(4096)
                    if not chunk:
                        break
                    final += chunk
                self.assertTrue(final.startswith(b"HTTP/1.1 200 "), final[:120])
        finally:
            if proxy is not None:
                proxy.close()
            upstream.shutdown()
            upstream.server_close()

    def test_pipelined_request_after_body_tail_is_served_not_dropped(self):
        # (x): with a buffered raw stream, the body-tail read1 retains the
        # glued pipelined request inside the BufferedReader where
        # has_buffered_data (wrapper bytearray only) and the select gate
        # cannot see it; the connection then idles to the close and DROPS a
        # fully buffered valid request. The unbuffered raw stream keeps every
        # byte visible to the wrapper.
        class Upstream(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers["Content-Length"]))
                body = b'{"ok": true}'
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        proxy = None
        try:
            proxy = self._proxy(upstream.server_port)
            capability = proxy.settings["advanced"]["saved_models"][0]["api_key"]
            request = (f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                       f"Authorization: Bearer {capability}\r\nContent-Length: 2\r\n\r\n")
            request2 = (f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n"
                        f"Authorization: Bearer {capability}\r\nContent-Length: 2\r\n\r\n")
            with socket.create_connection(("127.0.0.1", proxy.server.server_port),
                                          timeout=10) as sock:
                sock.settimeout(8)
                # Deterministic strand shape (N4): headers first (CL 4), then
                # one body byte, then the body tail GLUED to the pipelined
                # second request in a single send. The blocked body read pulls
                # the whole glued send into one raw call and - with a buffered
                # raw stream - retains the second request inside the
                # BufferedReader where has_buffered_data (wrapper bytearray
                # only) and the select gate cannot see it.
                sock.sendall(request.encode())
                sock.sendall(b"{")
                time.sleep(0.6)  # the server must be parked inside the body read
                sock.sendall(b"}" + request2.encode() + b"{}")
                data = b""
                deadline = time.monotonic() + 6
                while time.monotonic() < deadline:
                    chunk = sock.recv(4096)
                    if not chunk:
                        break
                    data += chunk
                    if data.count(b"HTTP/1.1 200") >= 2:
                        break
                self.assertGreaterEqual(
                    data.count(b"HTTP/1.1 200"), 2,
                    "the pipelined second request must be served, not idled out "
                    f"(received {len(data)} bytes: {data[:200]!r})")
        finally:
            if proxy is not None:
                proxy.close()
            upstream.shutdown()
            upstream.server_close()


class TwoTurnArtifactAuditReplayTests(unittest.TestCase):
    """round-r35 review P2: the artifact case rewrites the same
    primary/report.md across its two turns (turn 0 grades 待验收, turn 1
    rewrites it to 已验收). Both turns pass at delivery because the grader
    sees each turn's own file state; the audit then read the FINAL file for
    both turns, failed turn 0 (待验收 missing from the rewritten file), and
    the summary fell from two passed turns to one and from one passed family
    to zero. The grader must persist per-turn evidence and the audit must
    replay against it; archives written before the evidence existed must
    keep the grader's settled values instead of substituting the final
    version for the first turn."""

    PROMPT_0 = "创建 report.md，标题为项目周报，写明接口联调已完成、当前状态待验收。完成后交付。"
    PROMPT_1 = "将刚才周报的状态改为已验收，保留其他内容，交付更新后的版本。"
    TURN_0_REPORT = "项目周报：接口联调已完成，当前状态待验收。"
    TURN_1_REPORT = "项目周报：接口联调已完成，当前状态已验收。"

    def build_archive(self, root):
        """A complete two-turn artifact trial as a real run leaves it.

        Each turn is graded through the suite grader against the file state
        that turn actually delivered (待验收, then 已验收), so the receipt
        rows carry the grader's settled all-True verdicts and the trial
        carries whatever per-turn evidence the grader persists."""
        trial = root / "m0-r0-artifact"
        primary = trial / "primary"
        primary.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps(
            {"prompts": [self.PROMPT_0, self.PROMPT_1]}), encoding="utf-8")
        (trial / "home" / "sessions").mkdir(parents=True)
        user_0 = {"role": "user", "content": [{"type": "text", "text": self.PROMPT_0}]}
        user_1 = {"role": "user", "content": [{"type": "text", "text": self.PROMPT_1}]}
        present = {"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "mcp_pinvou3_present_artifact",
             "input": {"path": str(primary / "report.md")}},
            {"type": "tool_result", "tool_use_id": "t1", "is_error": False}]}
        (trial / "home/sessions/s.json").write_text(json.dumps(
            {"messages": [user_0, present, user_1, present]}), encoding="utf-8")
        report = {"status": "completed", "session_id": "s", "tool_events": []}
        (trial / "response-0.json").write_text(json.dumps(report), encoding="utf-8")
        (trial / "response-1.json").write_text(json.dumps(report), encoding="utf-8")
        rows = []
        for turn, content in ((0, self.TURN_0_REPORT), (1, self.TURN_1_REPORT)):
            (primary / "report.md").write_text(content, encoding="utf-8")
            checks = suite.checks_for("artifact", turn, trial, trial / "home",
                                      report, "", {}, events=None)
            self.assertTrue(all(checks.values()),
                            f"turn {turn} must pass at delivery against its own state")
            row = {"variant": "v", "model_id": "m1", "model": "m1-display",
                   "repetition": 0, "scenario": "artifact", "turn": turn,
                   "status": "completed", "passed": True, "checks": checks,
                   "elapsed_secs": 1.0, "return_code": 0, "tool_calls": 1,
                   "failed_tools": 0, "tool_names": ["mcp_pinvou3_present_artifact"],
                   "usage": None, "model_requests": [], "run_id": "run1053"}
            rows.append(row)
        (root / "results.jsonl").write_text(
            "\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({
            "variant": "v", "model_ids": ["m1"], "scenarios": ["artifact"],
            "repetitions": 1, "run_id": "run1053"}), encoding="utf-8")
        return rows

    @staticmethod
    def audited_rows(root):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            audit.audit(root)
        return [json.loads(line) for line in out.getvalue().strip().splitlines()]

    def summary_report(self, root, audited):
        # The documented replay chain: audit stdout flows into the suite
        # summarizer, whose manifest reconciliation reads the archive beside
        # the audited rows file.
        class _CapturingStdout(io.StringIO):
            def reconfigure(self, *args, **kwargs):
                return None
        sum_eval = load_module("replay_sum_eval", "summarize-prompt-eval.py")
        audited_file = root / "audited.jsonl"
        audited_file.write_text(
            "\n".join(json.dumps(row) for row in audited) + "\n", encoding="utf-8")
        out = _CapturingStdout()
        with contextlib.redirect_stdout(out), \
                patch.object(sys, "argv", ["summarize-prompt-eval.py", str(audited_file)]):
            sum_eval.main()
        return json.loads(out.getvalue())[0]

    def test_audit_replays_each_turn_against_its_own_snapshot(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.build_archive(root)
            audited = self.audited_rows(root)
            self.assertEqual([row["turn"] for row in audited], [0, 1])
            for row in audited:
                self.assertTrue(row["automated_passed"])
                self.assertTrue(
                    row["passed"],
                    f"turn {row['turn']} passed at delivery and must survive the replay "
                    "against its own per-turn snapshot")
            self.assertTrue(audited[0]["checks"]["file_correct"])
            self.assertTrue(audited[1]["checks"]["file_correct"])
            self.assertTrue(audited[1]["checks"]["brief_fact_preserved"])
            summary = self.summary_report(root, audited)
            self.assertEqual(summary["passed_turns"], 2,
                             "both delivered turns must stay passed after audit+summary")
            self.assertEqual(summary["passed_families"], 1,
                             "the complete two-turn family must stay passed")
            self.assertEqual(summary["completeness"]["status"], "complete")

    def test_legacy_two_turn_archive_without_snapshot_keeps_carried_values(self):
        # Older archives have no first-turn snapshot. Substituting the final
        # (已验收) file for turn 0 would re-baseline the grader's settled
        # verdict; the audit must carry the grader's values for a turn that
        # has later turns after it, and keep recomputing the last turn from
        # the final file (no later turn can rewrite it).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.build_archive(root)
            for stale in root.glob("m0-r0-artifact/report-turn-*.json"):
                stale.unlink()
            audited = self.audited_rows(root)
            self.assertEqual([row["turn"] for row in audited], [0, 1])
            self.assertTrue(audited[0]["passed"],
                            "turn 0 keeps the grader's settled verdict without a snapshot")
            self.assertTrue(audited[0]["checks"]["file_correct"])
            self.assertTrue(audited[1]["passed"])
            self.assertTrue(audited[1]["checks"]["file_correct"])
            self.assertTrue(audited[1]["checks"]["brief_fact_preserved"])

    def test_snapshot_disagreement_still_fails_the_recomputed_check(self):
        # The per-turn evidence keeps its anti-laundering power: a carried
        # True over a snapshot showing the turn's file lacked the accepted
        # marker must not survive the replay. The recompute stays per-check
        # accurate: the preserved 接口联调 fact in the older snapshot is
        # still true and keeps its own check.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.build_archive(root)
            evidence = root / "m0-r0-artifact" / "report-turn-1.json"
            evidence.write_text(json.dumps(
                {"report.md": self.TURN_0_REPORT}, ensure_ascii=True), encoding="utf-8")
            audited = self.audited_rows(root)
            self.assertFalse(audited[1]["checks"]["file_correct"],
                             "the snapshot shows turn 1 never delivered 已验收")
            self.assertTrue(audited[1]["checks"]["brief_fact_preserved"],
                            "the recompute judges each fact, not the whole row")
            self.assertFalse(audited[1]["passed"])

    def test_grader_persists_the_graded_content_per_turn(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.build_archive(root)
            trial = root / "m0-r0-artifact"
            for turn, content in ((0, self.TURN_0_REPORT), (1, self.TURN_1_REPORT)):
                stored = json.loads(
                    (trial / f"report-turn-{turn}.json").read_text(encoding="utf-8"))
                self.assertEqual(stored, {"report.md": content},
                                 f"turn {turn} evidence must be the graded content")


class SuiteSnapshotFailureContainmentPins(unittest.TestCase):
    """Round-r40 review P2-3: a snapshot I/O error escaped the grading call
    AFTER the paid model turn — the response report was already saved
    (response-{turn}.json) but the error blew past the receipt append. The
    resume loop builds `done` from receipt rows, found no row for the turn,
    and sent the SAME paid turn again; the community driver already
    contained the identical failure as an explicit grade_contained row.
    The suite must persist a recoverable failure row (so resume never
    re-bills the turn) and the audit must treat that producer-generated row
    consistently (emit failed, never abort the batch)."""

    def _args(self, root):
        template = root / "template"
        template.mkdir()
        (template / "settings.json").write_text(json.dumps({"advanced": {
            "saved_models": [{"id": "fixture", "model": "no-provider"}]}}))
        binary = root / "stub-binary"
        binary.write_text("not executed; subprocess is stubbed")
        return SimpleNamespace(output=root / "output", home_template=template,
                               model_id=["fixture"], binary=binary,
                               variant="candidate", cases="artifact",
                               repetitions=1, unsandboxed_verifier=False)

    @staticmethod
    def _run_suite(args, calls, fail_snapshot_turn=None):
        real_write = suite.write

        def maybe_failing_write(path, text):
            path = Path(path)
            if (fail_snapshot_turn is not None
                    and path.name == f"report-turn-{fail_snapshot_turn}.json"):
                raise OSError("ENOSPC: synthetic snapshot failure")
            return real_write(path, text)

        def fake_bounded_run(argv, env=None, timeout=None, spawner=None):
            calls.append(Path(argv[1]).name)
            report = {"status": "completed", "session_id": "s",
                      "assistant_text": "项目周报：接口联调已完成，当前状态待验收。",
                      "tool_events": []}
            return SimpleNamespace(stdout=json.dumps(report), stderr="", returncode=0)

        with patch.object(suite.sandbox, "bounded_run", side_effect=fake_bounded_run), \
                patch.object(suite, "write", side_effect=maybe_failing_write), \
                contextlib.redirect_stdout(io.StringIO()):
            suite.run(args)

    def test_snapshot_write_failure_persists_a_recoverable_row(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self._args(root)
            calls = []
            # RED pre-fix: the OSError escaped run() entirely.
            self._run_suite(args, calls, fail_snapshot_turn=1)
            self.assertEqual(calls, ["request-0.json", "request-1.json"],
                             "both turns were sent once; the failure must not lose the run")
            rows = suite.load_receipts(args.output / "results.jsonl")
            self.assertEqual([(row["scenario"], row["turn"]) for row in rows],
                             [("artifact", 0), ("artifact", 1)],
                             "turn 1 must carry a receipt row despite the grading failure")
            contained = rows[1]["checks"]
            self.assertIs(contained["grade_contained"], False)
            self.assertIs(contained["completed"], False)
            self.assertFalse(rows[1]["passed"])
            self.assertTrue((args.output / "m0-r0-artifact" / "response-1.json").exists(),
                            "the saved response stays the recoverable evidence")

    def test_resume_after_contained_row_does_not_rebill_the_turn(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self._args(root)
            calls = []
            self._run_suite(args, calls, fail_snapshot_turn=1)
            self.assertEqual(len(calls), 2)
            # RED pre-fix: resume found no receipt row for turn 1 and sent
            # the same paid turn again (call counter 3, duplicate risk).
            self._run_suite(args, calls)
            self.assertEqual(calls, ["request-0.json", "request-1.json"],
                             "resume must not re-send the contained turn")
            rows = suite.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 2, "no duplicate receipt rows on resume")

    def test_contained_row_audits_through_as_failed(self):
        # The suite producer shape and the audit consumer meet: the run
        # directory with one contained row must audit end to end, emitting
        # the row as an explicit failure instead of aborting on the missing
        # per-scenario keys (round-r40 review P2-3 audit leg).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self._args(root)
            calls = []
            self._run_suite(args, calls, fail_snapshot_turn=1)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                audit.audit(args.output)
            emitted = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertEqual(len(emitted), 2)
            self.assertIs(emitted[1]["checks"]["grade_contained"], False)
            self.assertFalse(emitted[1]["passed"])
            self.assertFalse(emitted[1]["automated_passed"])


if __name__ == "__main__":
    unittest.main()
