"""Round-r5 pins for PR #1053 verifier-child path hygiene (review P2-1).

Machine-sealed finding: `_clean_child_env` let the host PYTHONPATH survive
into the plain-subprocess verifier child, and the in-child sys.path purge
removes only '' and the literal cwd — so a PYTHONPATH entry naming the
workspace through a symlink (a non-physical path alias) survived the purge
and -P alike, letting a planted json.py read the raw salt line and forge a
salt-valid zero-test PINVOU_UNITTEST pass. The parent now strips PYTHONPATH
(and the bytecode-cache overrides) from every verifier child env; these
pins seal the discriminator, an honest control, and the oracle's type-safe
index reconciliation."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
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


if __name__ == "__main__":
    unittest.main()
