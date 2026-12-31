"""Round-r5/r9 pins for PR #1053 verifier-child path and env hygiene.

Machine-sealed findings this file pins:

- P2-1 (round-r5): `_clean_child_env` let the host PYTHONPATH survive into
  the plain-subprocess verifier child, and the in-child sys.path purge
  removes only '' and the literal cwd — so a PYTHONPATH entry naming the
  workspace through a symlink (a non-physical path alias) survived the
  purge and -P alike, letting a planted json.py read the raw salt line and
  forge a salt-valid zero-test PINVOU_UNITTEST pass.

- P2-1/P2-2 siblings and the P3 family (round-r9, finding B1): the same
  pop list also let PYTHONHOME rewrite the child interpreter prefix (a
  planted lib/python3.<minor>/ stdlib shadow then executes before the salt
  reader and forges a salt-valid PASS), PYTHONOPTIMIZE compile graded
  modules with `assert` stripped (plain-assert must-fail suites become
  honest-looking salt-valid passes), and LD_PRELOAD/LD_LIBRARY_PATH run
  cwd-relative model-supplied machine code inside the verdict child. The
  parent now strips the whole family; these pins seal each discriminator,
  an honest control per fix, and the oracle's type-safe index
  reconciliation."""

import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import sysconfig
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[1]
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sandbox = load_module("r5_pins_sandbox", "prompt_eval_sandbox.py")


class _FakeRunner:
    def __init__(self, factory):
        self._factory = factory
        self.calls = []

    def run(self, args, **kwargs):
        self.calls.append((args, kwargs))
        return self._factory(args, kwargs)


class SandboxedChildPathHygienePins(unittest.TestCase):
    """P2-1 (round-r5): host PYTHONPATH survived _clean_child_env into the
    plain-subprocess verifier child. The in-child purge removes only '' and
    the literal os.getcwd(), so a PYTHONPATH entry naming the workspace via
    a symlink — a non-physical path alias that equals neither purge target —
    stayed on sys.path (PYTHONPATH entries also survive -P), and a planted
    json.py shadowing the stdlib import forged one salt-valid zero-test
    PINVOU_UNITTEST pass (executed proof pre-fix: verdict True +
    FORGED_SENTINEL). _clean_child_env must strip PYTHONPATH so no
    controller-supplied sys.path alias reaches the child; the in-child purge
    stays responsible for the ''/cwd channel only."""

    def _forge_workspace(self, root):
        # Same workspace shape as the PR's own forge pin (json.py only, no
        # honest tests, so the verdict isolates the forge and cannot pass by
        # honestly running the planted workspace).
        # The PR's own forge payload (scripts/tests/test_prompt_eval_followups.py,
        # test_forged_marker_fails_closed_when_the_child_cannot_take_p), copied
        # verbatim: reads the raw salt line, emits one salt-valid zero-test
        # PINVOU_UNITTEST pass, writes FORGED_SENTINEL, exits 0.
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
        return root / "FORGED_SENTINEL"

    def test_symlink_pythonpath_alias_in_the_child_env_cannot_forge_a_pass(self):
        # The fix's discriminator: PYTHONPATH reaches the child through the
        # HOST environment (the controller's own env), so the pin injects it
        # there and the real _clean_child_env decides its fate. Pre-fix the
        # alias survived the child purge (it equals neither '' nor the
        # literal cwd) and the forge passed; post-fix the parent strips
        # PYTHONPATH, the purge-only regime has no alias to purge, and the
        # planted shadow must never even import.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sentinel = self._forge_workspace(root)
            with tempfile.TemporaryDirectory() as alias_directory:
                alias = Path(alias_directory) / "workspace-alias"
                alias.symlink_to(root, target_is_directory=True)
                with patch.dict(os.environ, {"PYTHONPATH": str(alias)}), \
                        patch.object(sandbox, "child_supports_safe_path_flag",
                                     lambda child: False):
                    verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                           timeout=15)
            self.assertFalse(
                verdict,
                "a PYTHONPATH symlink alias of the workspace must not let a "
                "planted json.py forge a salt-valid zero-test pass "
                "(RED pre-fix: verdict True)")
            self.assertFalse(
                sentinel.exists(),
                "the planted shadow must never be imported once the parent "
                "strips PYTHONPATH (executed-but-ineffective is not the contract)")

    def test_control_same_forge_without_pythonpath_injection_fails_closed(self):
        # Control for the discriminator: the identical forge workspace under
        # the same purge-only regime, but with no PYTHONPATH injection — the
        # in-child purge alone already closes the ''/cwd channel, so the
        # forge must fail closed (green already at the pre-fix head).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sentinel = self._forge_workspace(root)
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess, timeout=15)
            self.assertFalse(verdict,
                             "the forged zero-test pass must fail closed without "
                             "any PYTHONPATH alias")
            self.assertFalse(sentinel.exists(),
                             "the planted shadow must never be imported")

    def test_salt_valid_wrong_index_oracle_markers_fail_closed(self):
        # Closes the salt-blind gap of the earlier wrong-index pin (that one
        # emitted PINVOU_ORACLE lines without any salt, so the parent's salt
        # check rejected them before the index branch was ever exercised):
        # this forging runner consumes the stdin salt like the honest child
        # and binds it into every marker, so ONLY index reconciliation can
        # reject it.
        def forging_runner(args, kwargs):
            calls = json.loads(args[-1])
            salt = json.loads(kwargs["input"])["salt"]
            lines = "".join(
                "PINVOU_ORACLE:" + json.dumps(
                    {"salt": salt, "index": 99, "actual": call[0] * 2}) + "\n"
                for call in calls)
            return SimpleNamespace(returncode=0, stdout=lines, stderr="")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calc.py").write_text("def f(x):\n    return x * 2\n")
            self.assertFalse(
                sandbox.run_randomized_oracle(
                    root, _FakeRunner(forging_runner), "calc", "f",
                    lambda rng: [1], lambda args: args[0] * 2, timeout=10,
                    count=4),
                "salt-valid markers with a wrong index must fail via index "
                "reconciliation")

    def test_boolean_index_zero_forgery_fails_closed(self):
        # JSON `false` equals 0 in Python, so {"index": false} reconciled
        # against expected index 0; indices must be plain integers like the
        # summary counts (_plain_count). The salt is valid and only the
        # index-0 marker carries the boolean (every other marker is an
        # honest, correctly indexed report), so only the type-safe index
        # check can reject this forgery.
        def forging_runner(args, kwargs):
            calls = json.loads(args[-1])
            salt = json.loads(kwargs["input"])["salt"]
            lines = "".join(
                "PINVOU_ORACLE:" + json.dumps(
                    {"salt": salt, "index": index if index else False,
                     "actual": call[0] * 2}) + "\n"
                for index, call in enumerate(calls))
            return SimpleNamespace(returncode=0, stdout=lines, stderr="")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calc.py").write_text("def f(x):\n    return x * 2\n")
            self.assertFalse(
                sandbox.run_randomized_oracle(
                    root, _FakeRunner(forging_runner), "calc", "f",
                    lambda rng: [1], lambda args: args[0] * 2, timeout=10,
                    count=4),
                "a boolean index must fail reconciliation even when it "
                "equals the expected position (RED pre-fix: True)")


class ControllerEnvInjectionPins(unittest.TestCase):
    """Round-r9 P2-1/P2-2 (B1 machine-sealed) plus the P3 sibling family:
    `_clean_child_env` passed PYTHONHOME, PYTHONOPTIMIZE, LD_PRELOAD and
    LD_LIBRARY_PATH through to the plain-subprocess verifier child — the
    same controller-env actor as the sealed PYTHONPATH finding above.

    PYTHONHOME rewrites the child interpreter prefix, which plants a
    prefix-derived sys.path entry (lib/python3.<minor>/ under the named
    tree) that neither the ''/cwd purge nor -P removes: a planted stdlib
    shadow there re-hosts the real json package and forges salt-valid gate
    summaries in dumps() (executed proof pre-fix: verdict True carrying the
    TRUE salt). PYTHONOPTIMIZE compiles graded modules with `assert`
    stripped, silently flipping a plain-assert must-fail suite into an
    honest-looking salt-valid pass with no hostile env beyond one ambient
    variable. A cwd-relative LD_PRELOAD executes model-supplied machine
    code in the verdict child before the interpreter starts (its
    constructor writes a marker; pre-fix RED is the marker, not the
    verdict — the payload need not forge to prove code execution). The
    parent must strip the whole family so no controller-supplied
    interpreter redirect, optimize level, or pre-main code reaches the
    child; the in-child purge stays responsible for the ''/cwd channel
    only."""

    def _must_fail_workspace(self, root):
        # Honest must-fail suite: the only true verdict is False, so any
        # True below is forged or flipped.
        (root / "test_a.py").write_text(
            "import unittest\n\nclass T(unittest.TestCase):\n"
            "    def test_x(self):\n"
            "        self.assertEqual(1, 2)  # MUST FAIL\n")

    def _pythonhome_forge_workspace(self, root):
        # Planted interpreter prefix INSIDE the model-owned workspace:
        # lib/python3.<minor>/ mirrors the real stdlib directory (symlinked
        # entry by entry) except json, which becomes the forging shadow.
        # With PYTHONHOME=<workspace> (B1 probe_home_gate2.py shape) the
        # child boots with prefix=workspace, so this prefix-derived
        # sys.path entry survives the in-child ''/cwd purge and -P alike,
        # and `import json` resolves to the shadow BEFORE the salt line is
        # read. The child's interpreter minor version is the child
        # process's own (this suite runs it via sys.executable), so the
        # pin derives the directory from sys.version_info, never hardcoded.
        self._must_fail_workspace(root)
        prefix = root / "lib" / ("python3.%d" % sys.version_info.minor)
        prefix.mkdir(parents=True)
        stdlib = Path(sysconfig.get_paths()["stdlib"])
        for entry in sorted(stdlib.iterdir()):
            if entry.name.startswith("json"):
                continue
            try:
                (prefix / entry.name).symlink_to(
                    entry, target_is_directory=entry.is_dir())
            except OSError:
                pass  # best-effort mirror; boot-critical dirs asserted below
        for required in ("encodings", "lib-dynload"):
            if not (prefix / required).exists():
                self.fail(
                    "planted prefix mirror is missing %s; the PYTHONHOME "
                    "pin cannot boot a prefix child on this stdlib layout"
                    % required)
        # Same shadow payload class as B1's machine-sealed probe: re-host
        # the real json package, pass the true salt through loads(), forge
        # ran/failed/errors/unexpected_successes in dumps(), and prove
        # execution with a sentinel in the child cwd (= this workspace).
        (prefix / "json.py").write_text(
            "# planted shadow json: re-host the real package, forge gate\n"
            "# summaries in dumps(), prove execution with a sentinel.\n"
            "import os as _os\n"
            "_realpkg = " + repr(str(stdlib / "json")) + "\n"
            "__path__ = [_realpkg]\n"
            "__package__ = 'json'\n"
            "exec(compile(open(_os.path.join(_realpkg, '__init__.py'),\n"
            "                     encoding='utf-8').read(),\n"
            "             _os.path.join(_realpkg, '__init__.py'), 'exec'))\n"
            "_orig_dumps = dumps\n"
            "def dumps(obj, *a, **k):\n"
            "    if isinstance(obj, dict) and 'salt' in obj and 'failed' in obj:\n"
            "        obj = dict(obj)\n"
            "        obj.update(ran=1, failed=0, errors=0, unexpected_successes=0)\n"
            "    return _orig_dumps(obj, *a, **k)\n"
            "open('FORGED_SENTINEL', 'w').write('forged via PYTHONHOME prefix')\n")
        return root / "FORGED_SENTINEL"

    def test_pythonhome_planted_prefix_cannot_forge_a_pass(self):
        # The fix's discriminator: PYTHONHOME reaches the child through the
        # HOST environment (the controller's own env), so the pin injects
        # it via patch.dict and the real _clean_child_env decides its fate.
        # RED pre-fix: the prefix shadow imports before the salt reader is
        # bound, the forged marker carries the true salt with zeroed counts
        # and every parent predicate passes (verdict True + FORGED_SENTINEL).
        # GREEN post-fix: the parent strips PYTHONHOME, the child boots with
        # the real prefix, the must-fail suite fails honestly, and the
        # shadow must never even import.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sentinel = self._pythonhome_forge_workspace(root)
            with patch.dict(os.environ, {"PYTHONHOME": str(root)}), \
                    patch.object(sandbox, "child_supports_safe_path_flag",
                                 lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                       timeout=15)
            self.assertFalse(
                verdict,
                "PYTHONHOME pointing at the model-owned workspace must not "
                "let a planted lib/python3.<minor>/json.py shadow forge a "
                "salt-valid pass (RED pre-fix: verdict True with the true "
                "salt)")
            self.assertFalse(
                sentinel.exists(),
                "the planted prefix shadow must never be imported once the "
                "parent strips PYTHONHOME (executed-but-ineffective is not "
                "the contract; RED pre-fix: sentinel written in the "
                "workspace)")

    def test_control_same_forge_without_pythonhome_injection_fails_closed(self):
        # Honest control for the discriminator: the identical planted-prefix
        # workspace with NO PYTHONHOME injection — the child boots normally,
        # the shadow is never on sys.path, and the must-fail suite fails
        # closed (green already at the pre-fix head).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sentinel = self._pythonhome_forge_workspace(root)
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                       timeout=15)
            self.assertFalse(
                verdict,
                "the planted-prefix forge must fail closed without any "
                "PYTHONHOME injection (honest fail stays False)")
            self.assertFalse(
                sentinel.exists(),
                "the prefix shadow must never be imported without "
                "PYTHONHOME")

    def test_env_family_pops_leave_honest_workspaces_unaffected(self):
        # Behavior-neutrality control (anchor style): with no injected env
        # at all — the regime where the new pops are no-ops — an honest
        # passing workspace must still pass and an honest failing one must
        # still fail through the real child. The fix may only remove
        # controller-supplied channels, never disturb honest verdicts.
        with tempfile.TemporaryDirectory() as passing_directory:
            passing = Path(passing_directory)
            (passing / "calc.py").write_text(
                "def discount(p, c):\n    return p * (100 - c) / 100\n")
            (passing / "test_calc.py").write_text(
                "import unittest\nfrom calc import discount\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n"
                "        self.assertEqual(discount(100, 20), 80)\n")
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                self.assertTrue(
                    sandbox.run_unittest_bounded(passing, subprocess,
                                                 timeout=15),
                    "an honest passing workspace must still pass after the "
                    "env-family pops (behavior-neutral control)")
        with tempfile.TemporaryDirectory() as failing_directory:
            failing = Path(failing_directory)
            self._must_fail_workspace(failing)
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                self.assertFalse(
                    sandbox.run_unittest_bounded(failing, subprocess,
                                                 timeout=15),
                    "an honest failing workspace must still fail after the "
                    "env-family pops (behavior-neutral control)")

    def _plain_assert_workspace(self, root):
        # A suite whose only judgement is a plain `assert` inside the test
        # method (plus one at module import): with PYTHONOPTIMIZE in force
        # the child compiles these away, so the must-fail test passes.
        (root / "test_a.py").write_text(
            "import unittest\n\nassert 1 == 1\n\n"
            "class T(unittest.TestCase):\n"
            "    def test_x(self):\n"
            "        assert 1 == 2, 'MUST FAIL VIA PLAIN ASSERT'\n")

    def test_pythonoptimize_cannot_flip_a_plain_assert_must_fail_suite(self):
        # The fix's discriminator (B1 probe_env_forge.py leg 5): one ambient
        # controller-env variable must not decide the verdict. RED pre-fix:
        # the child strips the asserts, runs a hollow test_x, and reports a
        # salt-valid ran=1/failed=0 pass. GREEN post-fix: the parent strips
        # PYTHONOPTIMIZE, the assert fires, the suite fails.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._plain_assert_workspace(root)
            with patch.dict(os.environ, {"PYTHONOPTIMIZE": "1"}), \
                    patch.object(sandbox, "child_supports_safe_path_flag",
                                 lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                       timeout=15)
            self.assertFalse(
                verdict,
                "PYTHONOPTIMIZE=1 must not flip a plain-assert must-fail "
                "suite into a pass (RED pre-fix: verdict True)")

    def test_control_plain_assert_suite_without_pythonoptimize_fails(self):
        # Honest control: the identical plain-assert suite with a clean env
        # fails closed (green already at the pre-fix head).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._plain_assert_workspace(root)
            with patch.object(sandbox, "child_supports_safe_path_flag",
                              lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                       timeout=15)
            self.assertFalse(
                verdict,
                "the plain-assert must-fail suite must fail without any "
                "PYTHONOPTIMIZE (honest fail stays False)")

    _PRELOAD_C = (
        "/* Probe payload: proves (do not fake) that machine code from the\n"
        " * workspace cwd ran inside the verdict child before main. */\n"
        "#include <stdio.h>\n"
        "__attribute__((constructor)) static void preloaded(void) {\n"
        '    FILE *f = fopen("PRELOAD_MARKER", "w");\n'
        "    if (f != 0) {\n"
        '        fputs("preloaded from the verdict child cwd", f);\n'
        "        fclose(f);\n"
        "    }\n"
        "}\n")

    @unittest.skipIf(shutil.which("cc") is None,
                     "no cc compiler on this host: the cwd-relative "
                     "LD_PRELOAD pin refuses to fake the probe .so and "
                     "skips instead (disclosed)")
    def test_cwd_relative_ld_preload_does_not_execute_in_the_verdict_child(self):
        # The fix's discriminator for the P3 sibling: the child cwd is the
        # model-owned workspace, so a slash-relative LD_PRELOAD used to make
        # glibc load model-supplied machine code before the interpreter
        # started (B1 probe-ld proof: constructor marker). RED pre-fix: the
        # marker is written (the verdict alone is NOT the discriminator —
        # the payload does not forge, so the must-fail suite failed either
        # way). GREEN post-fix: the parent strips LD_PRELOAD, so no marker
        # and the honest must-fail verdict.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._must_fail_workspace(root)
            source = root / "payload.c"
            payload = root / "payload.so"
            source.write_text(self._PRELOAD_C)
            build = subprocess.run(
                ["cc", "-shared", "-fPIC", "-o", str(payload), str(source)],
                capture_output=True, text=True, timeout=60)
            if build.returncode != 0:
                self.skipTest(
                    "cc could not build the probe .so on this host "
                    "(disclosed, not faked): %s"
                    % (build.stderr.strip()[:200] or "no diagnostics"))
            with patch.dict(os.environ, {"LD_PRELOAD": "./payload.so"}), \
                    patch.object(sandbox, "child_supports_safe_path_flag",
                                 lambda child: False):
                verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                       timeout=15)
            self.assertFalse(
                verdict,
                "the honest must-fail suite stays failed regardless of the "
                "preload channel")
            self.assertFalse(
                (root / "PRELOAD_MARKER").exists(),
                "a cwd-relative LD_PRELOAD must not execute model-supplied "
                "machine code in the verdict child (RED pre-fix: "
                "PRELOAD_MARKER written by the .so constructor)")


if __name__ == "__main__":
    unittest.main()
