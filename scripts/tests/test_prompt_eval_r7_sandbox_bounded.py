"""Round-r7/r10 pins for PR #1053 bounded verdict-lane capture (fix lane P1).

Machine-sealed findings this file pins:

- P2-1 (round-r7, seal-B1 measured): the verdict lanes
  (run_unittest_bounded / run_randomized_oracle, through
  VerifierSubprocess.run -> run_isolated -> plain subprocess.run) buffered
  model-owned child stdout/stderr unboundedly (capture_output=True). Seal
  measurement: parent RSS ~2.2 GiB per second of flood, so the 10-15 s
  verdict timeouts never fire — OOM kills the controller first, the
  receipt is lost, and resume re-spends real model calls. The fix ports
  the proven extra_api._run_bounded reader-thread cap
  (MAX_CHILD_CAPTURE_BYTES per stream; on exceed the read end drops so the
  flooding child dies on its next write) into sandbox.bounded_run and
  routes the single choke point run_isolated() — and therefore both
  verdict lanes and every driver — through it. Fail-closed shape: the
  returned result carries capture_exceeded=True, the named
  child_output_exceeded_capture_cap reason (capture_reason attribute and a
  controller note appended to the returned stderr — the channel the model
  lane persists to stderr-<turn>.log), and a forced nonzero returncode,
  which the lanes' existing `returncode != 0` check grades as a child
  failure. Patch-site compatibility contract: tests that patch
  run_isolated (or VerifierSubprocess.run) entirely keep bypassing the
  cap; only the REAL routing is capped.

- B7-3: `unexpected_successes` was the only marker count read with a
  .get(..., 0) default, so an omission shape (a marker that omits the key)
  graded as zero unexpected successes. The shipped child always writes the
  key; the parent now requires it like ran/failed/errors.

- B1 P3s: LD_AUDIT (glibc audit modules execute before main — a pre-main
  code-execution channel, machine-proven by lane B1) and PYTHONUSERBASE
  (redirects the per-user site-packages tree; site imports usercustomize
  from it before the child program runs — a pre-salt shadow) survived
  _clean_child_env.

- M13 (fail-safe seal): no pin covered the probe-under-clean-env half of
  child_supports_safe_path_flag — every other env-hostility injection
  stubs the probe, and capability tests ran under the ambient env only.
  This file runs the REAL probe under a hostile PYTHONHOME; the RED proof
  is mutant-based because the clean-env fix itself already shipped (see
  the pin comment).
"""

import contextlib
import errno
import importlib.util
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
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


sandbox = load_module("r7_bounded_sandbox", "prompt_eval_sandbox.py")

CAP_REASON = "child_output_exceeded_capture_cap"


class _FakeRunner:
    def __init__(self, factory):
        self._factory = factory
        self.calls = []

    def run(self, args, **kwargs):
        self.calls.append((args, kwargs))
        return self._factory(args, kwargs)


def _honest_test_files(root):
    (root / "calculator.py").write_text(
        "def discount(p, c):\n    return p * (100 - c) / 100\n")
    (root / "test_a.py").write_text(
        "import unittest\nfrom calculator import discount\n\n"
        "class T(unittest.TestCase):\n"
        "    def test_a(self):\n"
        "        self.assertEqual(discount(100, 20), 80)\n")


def _must_fail_test_file(root):
    (root / "test_a.py").write_text(
        "import unittest\n\n"
        "class T(unittest.TestCase):\n"
        "    def test_x(self):\n"
        "        self.assertEqual(1, 2)  # MUST FAIL\n")


_FLOOD_TEST_FILE = (
    "import unittest\n\n"
    "class Flood(unittest.TestCase):\n"
    "    def test_flood_stdout(self):\n"
    "        chunk = 'X' * (1024 * 1024)\n"
    "        for _ in range(64):\n"
    "            print(chunk, flush=True)\n")

# 64 MiB is small enough to buffer safely in the parent (the RED leg does
# exactly that) and large enough to cross the 8 MiB cap three dozen times.
_FLOOD_CHILD = (
    "import sys\n"
    "chunk = 'X' * (1024 * 1024)\n"
    "for _ in range(64):\n"
    "    sys.stdout.write(chunk)\n"
    "    sys.stdout.flush()\n")


class BoundedCapturePins(unittest.TestCase):
    """P2-1 (round-r7, seal-B1 measured): verdict-lane capture was
    unbounded. The cap must (a) fail the flooding child closed with the
    named reason on BOTH verdict-lane shapes — the real sandboxed
    run_unittest_bounded lane and the run_isolated choke point every
    driver reaches — (b) leave honest output byte-exact, and (c) keep the
    proven bounded_run API semantics (TimeoutExpired, text+replace,
    stdin-first-line salt channel, sandboxed default spawner)."""

    def test_capture_cap_is_8mib_per_stream(self):
        cap = getattr(sandbox, "MAX_CHILD_CAPTURE_BYTES", None)
        self.assertEqual(
            cap, 8 * 1024 * 1024,
            "the shared capture cap constant must exist and match the "
            "extra_api ceiling (RED pre-fix: attribute absent)")

    def _bounded_run_api(self):
        run = getattr(sandbox, "bounded_run", None)
        if run is None:
            self.fail("sandbox.bounded_run is missing (RED pre-fix: the "
                      "shared capped runner does not exist yet)")
        return run

    def test_flood_child_fails_the_sandboxed_unittest_verdict_closed(self):
        # The fix's discriminator on the REAL verdict lane: an honest
        # passing suite plus 64 MiB of stdout flood. RED pre-fix: the
        # parent buffered the whole flood, the suite passed honestly, and
        # the verdict was True (seal-B1: ~1.1 GiB parent RSS per half
        # second of flood, timeouts never reached). GREEN post-fix: the
        # cap breaks the pipe, the flooding child dies on its next write,
        # and the forced nonzero returncode grades the run as a child
        # failure. Skipped only on hosts without bubblewrap — the cap
        # itself is pinned host-independently by the choke-point pins.
        if not sandbox.isolation_available():
            self.skipTest("real sandboxed verdict lane requires bubblewrap "
                          "(the cap is pinned host-independently by the "
                          "choke-point pins below)")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            _honest_test_files(root)
            (root / "test_flood.py").write_text(_FLOOD_TEST_FILE)
            verdict = sandbox.run_unittest_bounded(root, None, timeout=30)
        self.assertFalse(
            verdict,
            "a 64 MiB stdout flood must fail the sandboxed unittest "
            "verdict closed (RED pre-fix: verdict True — the flood was "
            "buffered unboundedly and the honest suite passed)")

    def test_flood_child_fails_closed_through_the_run_isolated_choke_point(self):
        # Always-on leg (no bubblewrap needed): the same flood through
        # run_isolated, the single choke point that underlies both verdict
        # lanes and the community driver's model turn. RED pre-fix: exit 0
        # with the whole flood buffered into parent memory. Post-fix: the
        # named reason surfaces in the returned stderr (the channel the
        # model lane persists next to the receipts) and via the
        # capture_reason attribute.
        result = sandbox.run_isolated(
            [sys.executable, "-c", _FLOOD_CHILD],
            capture_output=True, text=True, timeout=30)
        self.assertNotEqual(
            result.returncode, 0,
            "a flooding child must not grade as a clean exit through the "
            "choke point (RED pre-fix: returncode 0 with 64 MiB buffered)")
        self.assertIn(
            CAP_REASON, result.stderr,
            "the named capture reason must surface in the returned stderr "
            "(RED pre-fix: empty)")
        self.assertTrue(
            getattr(result, "capture_exceeded", False),
            "the result must be marked capture_exceeded (RED pre-fix: "
            "attribute absent)")
        self.assertEqual(
            getattr(result, "capture_reason", None), CAP_REASON,
            "capture_reason must carry the named reason string (RED "
            "pre-fix: attribute absent)")

    def test_one_byte_past_the_cap_is_rejected_with_the_named_reason(self):
        # Boundary pin: MAX_CHILD_CAPTURE_BYTES + 1 byte is over the cap.
        over = getattr(sandbox, "MAX_CHILD_CAPTURE_BYTES",
                      8 * 1024 * 1024) + 1
        code = "import sys\nsys.stdout.write('X' * %d)\nsys.stdout.flush()\n" % over
        result = sandbox.run_isolated([sys.executable, "-c", code],
                                      capture_output=True, text=True,
                                      timeout=30)
        self.assertTrue(
            getattr(result, "capture_exceeded", False),
            "one byte past the cap must trip the capture ceiling (RED "
            "pre-fix: unbounded buffering, attribute absent)")
        self.assertIn(CAP_REASON, result.stderr,
                      "the named reason must surface at the boundary")
        self.assertNotEqual(result.returncode, 0,
                            "over-cap output must not grade as exit 0")

    def test_output_within_the_cap_round_trips_intact(self):
        # Boundary + honesty control: 1 KiB passes untouched, exit 0, and
        # no reason note pollutes the child's streams.
        code = ("import sys\n"
                "sys.stdout.write('x' * 1024)\n"
                "sys.stdout.flush()\n")
        result = sandbox.run_isolated([sys.executable, "-c", code],
                                      capture_output=True, text=True,
                                      timeout=30)
        self.assertEqual(result.returncode, 0,
                         "sub-cap output must not fail the child")
        self.assertEqual(result.stdout, "x" * 1024,
                         "sub-cap output must round-trip byte-exact")
        self.assertNotIn(CAP_REASON, result.stderr,
                         "honest runs must carry no capture note")
        self.assertIsNone(getattr(result, "capture_reason", None),
                          "capture_reason must be None without a trip")

    def test_output_exactly_at_the_cap_round_trips_intact(self):
        # Boundary pin (r8 verdict P3: the missing exactly-at-cap leg — the
        # file pinned cap+1 trips and 1 KiB passes, so a `>` -> `>=` mutant
        # in the drain loop's `len(chunks) + len(chunk) > capture_cap`
        # stayed green). Exactly MAX_CHILD_CAPTURE_BYTES bytes is the
        # largest honest payload: every chunk boundary sums to == cap, the
        # strict `>` never trips, and the run must round-trip byte-exact
        # with exit 0 and no capture note. Under the `>=` mutant the chunk
        # that completes the cap trips the ceiling and this leg goes RED
        # (capture_exceeded True, forced nonzero returncode, truncated
        # stream), so the boundary is pinned from both sides together with
        # the cap+1 leg above.
        cap = getattr(sandbox, "MAX_CHILD_CAPTURE_BYTES", 8 * 1024 * 1024)
        self.assertEqual(cap, 8 * 1024 * 1024)
        code = ("import sys\n"
                "sys.stdout.write('X' * %d)\n"
                "sys.stdout.flush()\n" % cap)
        result = sandbox.run_isolated([sys.executable, "-c", code],
                                      capture_output=True, text=True,
                                      timeout=30)
        self.assertIs(
            getattr(result, "capture_exceeded", True), False,
            "exactly-at-cap output must not trip the capture ceiling "
            "(mutant `>=` in the drain loop RED: the exactly-cap run is "
            "rejected as over-cap)")
        self.assertEqual(result.returncode, 0,
                         "exactly-at-cap output must not fail the child")
        self.assertEqual(result.stdout, "X" * cap,
                         "exactly-at-cap output must round-trip byte-exact")
        self.assertNotIn(CAP_REASON, result.stderr,
                         "an exactly-at-cap run must carry no capture note")
        self.assertIsNone(getattr(result, "capture_reason", None),
                          "capture_reason must be None without a trip")

    def test_over_cap_child_that_traps_epipe_and_exits_zero_is_forced_nonzero(self):
        # Round-r14 L8 F1: every earlier flood pin let the child die from
        # untrapped EPIPE (or hit timeout), so deleting the forced-nonzero
        # clause `if tripped and returncode == 0: returncode = 1` in
        # bounded_run left the entire suite green. Ignore SIGPIPE and trap
        # BrokenPipeError so the flooding child genuinely exits 0 after the
        # cap drops the read end: bounded_run must still force returncode=1
        # (while keeping a child's own nonzero exit code intact).
        code_exit_zero = (
            "import os, signal, sys\n"
            "if hasattr(signal, 'SIGPIPE'):\n"
            "    signal.signal(signal.SIGPIPE, signal.SIG_IGN)\n"
            "chunk = b'F' * (1024 * 1024)\n"
            "for _ in range(64):\n"
            "    try:\n"
            "        os.write(1, chunk)\n"
            "    except (BrokenPipeError, OSError):\n"
            "        break\n"
            "sys.exit(0)\n"
        )
        result = sandbox.run_isolated(
            [sys.executable, "-c", code_exit_zero],
            capture_output=True, text=True, timeout=30)
        self.assertTrue(
            getattr(result, "capture_exceeded", False),
            "flooding past the cap must mark capture_exceeded=True")
        self.assertEqual(getattr(result, "capture_reason", None), CAP_REASON)
        self.assertIn(CAP_REASON, result.stderr)
        self.assertEqual(
            result.returncode, 1,
            "a flooding child that traps BrokenPipeError and exits 0 must "
            "have its returncode forced to 1 (mutant deleting the "
            "`if tripped and returncode == 0: returncode = 1` guard RED: "
            "returns 0)")
        # Companion contract: a child's own nonzero exit code (e.g. 7) is
        # preserved rather than overwritten with 1.
        code_exit_seven = code_exit_zero.replace("sys.exit(0)", "sys.exit(7)")
        result_seven = sandbox.run_isolated(
            [sys.executable, "-c", code_exit_seven],
            capture_output=True, text=True, timeout=30)
        self.assertTrue(getattr(result_seven, "capture_exceeded", False))
        self.assertEqual(
            result_seven.returncode, 7,
            "a child's own nonzero exit code must be preserved when the cap "
            "trips")

    def test_bounded_run_timeout_raises_timeoutexpired(self):
        # Contract pin: the wall-clock timeout keeps its existing
        # TimeoutExpired semantics through the capped runner (the verdict
        # lanes' _spawn_failed and every driver's except clause rely on
        # it). Runs against the plain spawner so it holds on hosts without
        # bubblewrap; the default-spawner routing is pinned separately.
        run = self._bounded_run_api()
        with self.assertRaises(subprocess.TimeoutExpired):
            run([sys.executable, "-c", "import time; time.sleep(30)"],
                timeout=0.5, spawner=subprocess.run)

    def test_bounded_run_decodes_streams_as_text_with_replacement_chars(self):
        # Contract pin: stdout/stderr come back as str decoded with
        # errors="replace" (torn bytes must never crash grading before a
        # receipt exists — same posture as trial_file_text).
        run = self._bounded_run_api()
        code = ("import os\n"
                "os.write(1, b'ok \\xff bad')\n"
                "os.write(2, b'err \\xfe bad')\n")
        result = run([sys.executable, "-c", code],
                     timeout=15, spawner=subprocess.run)
        self.assertIsInstance(result.stdout, str)
        self.assertIn("\ufffd", result.stdout)
        self.assertIsInstance(result.stderr, str)
        self.assertIn("\ufffd", result.stderr)

    def test_bounded_run_carries_stdin_input_and_completedprocess_shape(self):
        # Contract pin: input_text reaches the child's stdin FIRST LINE
        # (the salt protocol's only secret channel) and the result is
        # CompletedProcess-compatible (args/returncode/stdout/stderr).
        run = self._bounded_run_api()
        argv = [sys.executable, "-c",
                "import sys; sys.stdout.write('STDIN:' + sys.stdin.readline())"]
        result = run(argv, input_text="SALT-LINE\n",
                     timeout=15, spawner=subprocess.run)
        self.assertEqual(result.args, argv)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "STDIN:SALT-LINE\n")

    def test_bounded_run_defaults_to_the_sandboxed_verifier_spawner(self):
        # Routing pin (the P3 delegation contract): with no explicit
        # spawner, bounded_run spawns through VerifierSubprocess.run with
        # parent-held pipe fds — so extra_api's thin delegate keeps the
        # sandboxed bwrap routing, and fault-injection doubles that return
        # their own stdout keep it (extra_api wire-pin compatibility).
        run = self._bounded_run_api()
        seen = {}

        def recording_run(argv, **kwargs):
            seen["argv"] = list(argv)
            seen["kwargs"] = kwargs
            return SimpleNamespace(returncode=0, stdout="DOUBLE", stderr="")

        with patch.object(sandbox.VerifierSubprocess, "run", recording_run):
            result = run([sys.executable, "-c", "pass"])
        self.assertEqual(seen["argv"], [sys.executable, "-c", "pass"])
        kwargs = seen["kwargs"]
        self.assertIsInstance(kwargs.get("stdout"), int,
                              "stdout must be a parent-held write fd")
        self.assertIsInstance(kwargs.get("stderr"), int,
                              "stderr must be a parent-held write fd")
        self.assertIsNone(kwargs.get("input"))
        self.assertIsNone(kwargs.get("timeout"))
        self.assertTrue(kwargs.get("text"))
        self.assertEqual(kwargs.get("errors"), "replace")
        self.assertEqual(result.stdout, "DOUBLE",
                         "a test double's own stdout must be preserved "
                         "(fault-injection wire-pin compatibility)")

    def _assert_all_fds_closed(self, fds, label):
        leaked = []
        for fd in fds:
            try:
                os.fstat(fd)
            except OSError as error:
                self.assertEqual(error.errno, errno.EBADF)
            else:
                leaked.append(fd)
                try:
                    os.close(fd)
                except OSError:
                    pass
        self.assertEqual(
            leaked, [],
            f"{label}: bounded_run leaked pipe fd(s) {leaked}")

    def test_bounded_run_closes_all_pipe_fds_when_first_thread_start_fails(self):
        # Round-r14 L1 F2: if Thread.start() fails on iteration 1 (stdout),
        # the inner handler closed only stdout_read and the outer except
        # closed only the write fds, leaking stderr_read. Every opened pipe
        # fd (both read ends and both write ends) must be closed on failure.
        run = self._bounded_run_api()
        for fail_on in (1, 2):
            with self.subTest(fail_on=fail_on):
                opened_fds = []
                real_pipe = os.pipe
                real_start = sandbox.threading.Thread.start
                start_calls = []

                def tracking_pipe():
                    r_fd, w_fd = real_pipe()
                    opened_fds.extend((r_fd, w_fd))
                    return r_fd, w_fd

                def failing_start(thread_obj):
                    start_calls.append(thread_obj)
                    if len(start_calls) == fail_on:
                        raise RuntimeError(
                            f"injected thread start failure #{fail_on}")
                    return real_start(thread_obj)

                with patch.object(sandbox.os, "pipe", tracking_pipe), \
                        patch.object(sandbox.threading.Thread, "start",
                                     failing_start):
                    with self.assertRaisesRegex(
                            RuntimeError,
                            f"injected thread start failure #{fail_on}"):
                        run(["/usr/bin/true"], spawner=subprocess.run)

                self.assertEqual(len(start_calls), fail_on)
                self.assertEqual(len(opened_fds), 4)
                self._assert_all_fds_closed(
                    opened_fds,
                    f"Thread.start failure #{fail_on}")

    def test_run_isolated_rejects_kwargs_the_capped_contract_cannot_honor(self):
        # The choke point maps only the kwargs the capped contract can
        # honor (cwd/env/timeout/input + always-on text capture). Anything
        # else — check=True, capture_output=False, text=False, a different
        # errors policy — must be rejected loudly instead of silently
        # dropping semantics (RED pre-fix: forwarded verbatim, no error).
        for kwargs in ({"check": True}, {"capture_output": False},
                       {"text": False}, {"text": True, "errors": "strict"}):
            with self.subTest(kwargs=kwargs):
                with self.assertRaises(ValueError):
                    sandbox.run_isolated(["/usr/bin/true"], **kwargs)

    def test_caller_owned_capture_fds_bypass_the_capped_wrapper(self):
        # Wiring-compatibility contract (extra_api._run_bounded's
        # pre-delegation shape): explicit stdout/stderr streams mean the
        # caller owns the capture plumbing and drains under its own cap —
        # the choke point must keep spawning directly under the minimal
        # host env (no interposed pipe pair, no forced returncode), and
        # must reject an incomplete pair instead of guessing.
        with tempfile.TemporaryFile("w+") as sink:
            result = sandbox.run_isolated(
                [sys.executable, "-c", "print('DIRECT')"],
                capture_output=True, text=True,
                stdout=sink, stderr=sink, timeout=15)
            sink.flush()
            sink.seek(0)
            self.assertEqual(sink.read(), "DIRECT\n",
                             "caller-owned plumbing must receive the child "
                             "bytes under the minimal host env")
        self.assertEqual(result.returncode, 0)
        self.assertIsNone(result.stdout,
                          "caller-owned plumbing must not be re-captured "
                          "into the result")
        self.assertIsNone(getattr(result, "capture_exceeded", None),
                          "caller-owned plumbing must stay outside the "
                          "capped result shape")
        with self.assertRaises(ValueError):
            sandbox.run_isolated([sys.executable, "-c", "pass"],
                                 capture_output=True, text=True, stdout=199)

    def test_run_isolated_rejects_capture_cap_with_caller_owned_fds(self):
        # Round-r14 L1 F4: capture_cap is in run_isolated's allowed kwargs
        # for the bounded_run branch, but the caller-owned stdout/stderr
        # branch bypasses bounded_run and previously ignored capture_cap
        # silently, violating the loud-rejection contract. Any non-None
        # capture_cap on the caller-owned branch must raise ValueError
        # before spawning; capture_cap without caller-owned fds still
        # routes through bounded_run and enforces that cap.
        for cap in (1024, 0):
            with self.subTest(capture_cap=cap):
                with tempfile.TemporaryFile("w+") as sink:
                    with self.assertRaisesRegex(ValueError, "capture_cap"):
                        sandbox.run_isolated(
                            [sys.executable, "-c", "print('SHOULD_NOT_RUN')"],
                            capture_output=True, text=True,
                            stdout=sink, stderr=sink, capture_cap=cap,
                            timeout=15)
                    sink.flush()
                    sink.seek(0)
                    self.assertEqual(
                        sink.read(), "",
                        "rejected call must fail before spawning the child")
        # Control: capture_cap without caller-owned fds still enforces the
        # caller-supplied ceiling through bounded_run.
        code = "import sys; sys.stdout.write('X' * 2048); sys.stdout.flush()"
        result = sandbox.run_isolated(
            [sys.executable, "-c", code],
            capture_output=True, text=True, capture_cap=1024, timeout=15)
        self.assertTrue(result.capture_exceeded)
        self.assertEqual(result.capture_reason, CAP_REASON)
        self.assertEqual(result.returncode, 1)
        self.assertIn(CAP_REASON, result.stderr)


class VerdictMarkerCountStrictnessPins(unittest.TestCase):
    """B7-3: `unexpected_successes` was the only marker count read with a
    .get(..., 0) default; the omission shape graded as zero unexpected
    successes. It is now required like ran/failed/errors (plain non-bool
    int). The shipped child always writes the key — the drift guard below
    keeps that invariant paired with the strictness."""

    def _verdict_with_marker(self, payload_builder):
        with tempfile.TemporaryDirectory() as directory:
            def factory(_args, kwargs):
                salt = json.loads(kwargs["input"])["salt"]
                payload = payload_builder(salt)
                return SimpleNamespace(
                    returncode=0,
                    stdout="PINVOU_UNITTEST:" + json.dumps(payload) + "\n",
                    stderr="")
            return sandbox.run_unittest_bounded(Path(directory),
                                                _FakeRunner(factory),
                                                timeout=5)

    def test_summary_omitting_unexpected_successes_fails_closed(self):
        verdict = self._verdict_with_marker(
            lambda salt: {"salt": salt, "ran": 2, "failed": 0, "errors": 0})
        self.assertFalse(
            verdict,
            "a marker omitting unexpected_successes must fail closed like "
            "a missing ran/failed/errors count (RED pre-fix: the "
            ".get(..., 0) default graded the omission as zero)")

    def test_control_summary_with_explicit_zero_unexpected_successes_passes(self):
        verdict = self._verdict_with_marker(
            lambda salt: {"salt": salt, "ran": 2,
                          "unexpected_successes": 0, "failed": 0,
                          "errors": 0})
        self.assertTrue(
            verdict,
            "the honest complete marker must still pass (strictness "
            "control)")

    def test_shipped_child_program_always_writes_the_marker_count(self):
        # Drift guard for the strictness pairing: the parent requires the
        # key only because the shipped child always emits it; if the child
        # program ever drops it, every honest verdict would fail closed.
        self.assertIn(
            "unexpected_successes", sandbox._UNITTEST_PROGRAM,
            "the shipped unittest child must keep emitting "
            "unexpected_successes (the parent requires it)")


class ChildEnvAuditChannelPins(unittest.TestCase):
    """B1 P3s (round-r10): LD_AUDIT and PYTHONUSERBASE survived
    _clean_child_env. LD_AUDIT names glibc audit modules that execute
    before main (la_version runs pre-interpreter — lane B1 machine
    proof), and PYTHONUSERBASE redirects the per-user site-packages tree
    that site imports usercustomize from before the child program runs —
    both pre-salt channels in the verdict child."""

    def test_clean_child_env_strips_ld_audit_and_pythonuserbase(self):
        with patch.dict(os.environ, {"LD_AUDIT": "/tmp/model-owned/audit.so",
                                     "PYTHONUSERBASE":
                                         "/tmp/model-owned/usersite"}):
            clean = sandbox._clean_child_env()
        self.assertNotIn(
            "LD_AUDIT", clean,
            "the pre-main audit channel must be stripped (RED pre-fix: "
            "the host value survived into the child env)")
        self.assertNotIn(
            "PYTHONUSERBASE", clean,
            "the user-site redirect must be stripped (RED pre-fix: the "
            "host value survived into the child env)")
        # Neutrality + existing strip intact: unlisted keys pass through,
        # the previously sealed family stays stripped.
        self.assertEqual(clean.get("PATH"), os.environ.get("PATH"),
                         "unlisted keys must pass through untouched")
        self.assertNotIn("PYTHONPATH", clean,
                         "the sealed PYTHONPATH strip must stay intact")

    def test_pythonuserbase_usercustomize_cannot_execute_in_the_verdict_child(self):
        # Behavioral discriminator (execution proof, not just env shape):
        # with PYTHONUSERBASE in the host env, site adds
        # $PYTHONUSERBASE/lib/pythonX.Y/site-packages to the child's
        # sys.path and imports usercustomize from it BEFORE the child
        # program runs — a pre-salt shadow channel. RED pre-fix: the
        # sentinel proves the planted module executed inside the verdict
        # child (the verdict alone is NOT the discriminator — an honest
        # must-fail suite fails either way, like the LD_PRELOAD pin).
        version_dir = "lib/python%d.%d/site-packages" % sys.version_info[:2]
        with tempfile.TemporaryDirectory() as directory:
            usersite = Path(directory) / "usersite"
            (usersite / version_dir).mkdir(parents=True)
            sentinel = Path(directory) / "USERSITE_SENTINEL"
            (usersite / version_dir / "usercustomize.py").write_text(
                "open(%r, 'w').write('user site shadow executed')\n"
                % str(sentinel))
            root = Path(directory) / "workspace"
            root.mkdir()
            _must_fail_test_file(root)
            with patch.dict(os.environ, {"PYTHONUSERBASE": str(usersite)}):
                verdict = sandbox.run_unittest_bounded(root, subprocess,
                                                       timeout=15)
            self.assertFalse(
                verdict,
                "the honest must-fail suite stays failed regardless of "
                "the user-site channel")
            self.assertFalse(
                sentinel.exists(),
                "PYTHONUSERBASE must not let a planted usercustomize "
                "execute inside the verdict child (RED pre-fix: sentinel "
                "written by the site import, before the salt reader was "
                "bound)")

    def test_new_env_pops_leave_honest_workspaces_unaffected(self):
        # Behavior-neutrality control (r5 anchor style): with both new
        # vars present but inert (an empty user site; an audit object
        # without la_version, which glibc warns about and ignores), an
        # honest passing workspace still passes and an honest failing one
        # still fails through the real child. The pops may only remove
        # controller-supplied channels, never disturb honest verdicts.
        inert_audit = ""
        for candidate in sorted(Path("/usr/lib").glob("*/libm.so.6")):
            inert_audit = str(candidate)
            break
        injected = {"PYTHONUSERBASE": ""}
        if inert_audit:
            injected["LD_AUDIT"] = inert_audit
        with tempfile.TemporaryDirectory() as passing_directory:
            passing = Path(passing_directory)
            _honest_test_files(passing)
            with patch.dict(os.environ, injected):
                self.assertTrue(
                    sandbox.run_unittest_bounded(passing, subprocess,
                                                 timeout=15),
                    "an honest passing workspace must still pass with "
                    "inert LD_AUDIT/PYTHONUSERBASE present "
                    "(behavior-neutral control)")
        with tempfile.TemporaryDirectory() as failing_directory:
            failing = Path(failing_directory)
            _must_fail_test_file(failing)
            with patch.dict(os.environ, injected):
                self.assertFalse(
                    sandbox.run_unittest_bounded(failing, subprocess,
                                                 timeout=15),
                    "an honest failing workspace must still fail with "
                    "inert LD_AUDIT/PYTHONUSERBASE present "
                    "(behavior-neutral control)")


class HostileEnvProbePins(unittest.TestCase):
    """M13 (fail-safe seal): no pin covered the probe-under-clean-env
    half of child_supports_safe_path_flag — every other env-hostility
    injection stubbed the probe, and the capability pins ran under the
    ambient env only. The real probe must keep reporting the child's TRUE
    -P capability under a hostile PYTHONHOME, because it probes with
    _clean_child_env() (which strips PYTHONHOME); a raw-env probe fails
    to boot (exit 1) and the lru_cache would keep a permanent purge-only
    downgrade (defense-in-depth loss: the ''/cwd purge still closes the
    alias channel, but -P is dropped for the process lifetime)."""

    def test_probe_reports_true_capability_under_hostile_pythonhome(self):
        # Disclosure (r8 verdict P3): `expected` deliberately tracks THIS
        # process's interpreter (sys.version_info >= (3, 11)), so the pin
        # is born-green on every host — but that makes it
        # vacuous-under-mutation in one direction per host: on a >=3.11
        # host a hardcoded-True mutant satisfies the equality (True ==
        # True), and on a <3.11 host a hardcoded-False mutant does. The
        # mechanism guard below (`test_probe_mechanism_...`) closes the
        # gap host-independently: it asserts the probe actually spawns the
        # real `-B -P` child and reports that child's observed verdict,
        # which no hardcoded return survives on any host.
        expected = sys.version_info >= (3, 11)
        probe = sandbox.child_supports_safe_path_flag
        try:
            with patch.dict(os.environ,
                            {"PYTHONHOME": "/nonexistent/garbage"}):
                probe.cache_clear()
                self.assertEqual(
                    probe(sys.executable), expected,
                    "under a hostile PYTHONHOME the probe must still "
                    "report the child's true -P capability because it "
                    "probes with _clean_child_env() (raw-env mutant RED: "
                    "the probe child fails to boot and caches False)")
        finally:
            probe.cache_clear()
            probe(sys.executable)  # re-warm under the ambient env
        # Control leg: the same probe under the ambient env agrees with
        # the interpreter's real capability.
        self.assertEqual(
            probe(sys.executable), expected,
            "the probe must agree with the ambient-env capability "
            "(control leg)")

    def test_probe_mechanism_spawns_the_real_child_and_reports_its_verdict(self):
        # Mechanism guard (any-host discriminator for the version-
        # conditional pin above): the probe must actually spawn
        # [child, -B, -P, -c, pass] under _clean_child_env() and return
        # exactly what that child did (exit 0 -> True). A mutant that
        # hardcodes its return and drops the spawn fails the spy counter
        # on every host; a mutant that spawns but ignores the child's
        # verdict fails the observed-outcome agreement on every host where
        # -P is rejected (the residual: on a >=3.11 host an
        # outcome-ignoring `return True` coincides with the truth and is
        # indistinguishable by construction — documented, not hidden).
        probe = sandbox.child_supports_safe_path_flag
        spawned = []
        real_run = sandbox.subprocess.run

        def spying_run(argv, **kwargs):
            spawned.append((list(argv), dict(kwargs)))
            return real_run(argv, **kwargs)

        try:
            probe.cache_clear()
            with patch.object(sandbox.subprocess, "run", spying_run):
                verdict = probe(sys.executable)
        finally:
            probe.cache_clear()
            probe(sys.executable)  # re-warm under the ambient env
        self.assertEqual(
            len(spawned), 1,
            "the probe must actually spawn the capability child (mutant "
            "with a hardcoded return and no spawn RED on any host: "
            "counter is 0)")
        argv, kwargs = spawned[0]
        self.assertEqual(
            argv[:3], [sys.executable, "-B", "-P"],
            "the probe child must carry the -B -P prefix it vouches for")
        self.assertIn("-c", argv, "the probe child must run -c code")
        self.assertEqual(
            kwargs.get("env"), sandbox._clean_child_env(),
            "the probe must run under _clean_child_env() (the hostile-env "
            "pin above depends on exactly that routing)")
        self.assertTrue(
            kwargs.get("capture_output"),
            "the probe must capture the child's streams")
        observed = real_run([sys.executable, "-B", "-P", "-c", "pass"],
                            capture_output=True, timeout=15,
                            env=sandbox._clean_child_env())
        self.assertEqual(
            verdict, observed.returncode == 0,
            "the probe verdict must equal the real child's observed "
            "behavior (outcome-ignoring mutant RED wherever -P is "
            "rejected)")


class BoundedRunTimeoutEvidencePins(unittest.TestCase):
    """Round-r8 P3: bounded_run discarded the drained bytes on the
    TimeoutExpired re-raise path, so the drivers' host-timeout except
    branches wrote empty stdout/stderr logs even when the child had
    produced real partial evidence (base attached its partial output).
    TimeoutExpired must keep raising, now carrying the drained (capped)
    bytes as the exception's stdout/stderr payload - the canonical bytes
    form the drivers already decode (utf-8/replace) into the per-turn
    logs."""

    def _bounded_run_api(self):
        run = getattr(sandbox, "bounded_run", None)
        if run is None:
            self.fail("sandbox.bounded_run is missing")
        return run

    def test_timeout_carries_the_drained_partial_output(self):
        run = self._bounded_run_api()
        code = ("import sys, time\n"
                "sys.stdout.write('PARTIAL EVIDENCE\\n')\n"
                "sys.stdout.flush()\n"
                "sys.stderr.write('PARTIAL STDERR\\n')\n"
                "sys.stderr.flush()\n"
                "time.sleep(30)\n")
        with self.assertRaises(subprocess.TimeoutExpired) as captured:
            run([sys.executable, "-c", code], timeout=2, spawner=subprocess.run)
        error = captured.exception
        self.assertIsInstance(error.stdout, bytes,
                              "the drained partial stdout must ride the "
                              "TimeoutExpired payload (RED pre-fix: None)")
        self.assertIn(b"PARTIAL EVIDENCE", error.stdout)
        self.assertIsInstance(error.stderr, bytes,
                              "the drained partial stderr must ride the "
                              "TimeoutExpired payload (RED pre-fix: None)")
        self.assertIn(b"PARTIAL STDERR", error.stderr)

    def test_timeout_payload_is_the_capped_prefix_of_a_flood(self):
        # A child that floods past the cap and then hangs: the attached
        # stdout is the capped prefix, never an unbounded buffer.
        # The child traps BrokenPipeError so it survives the cap-trip EPIPE
        # kill and genuinely reaches the wall-clock timeout: the attached
        # stdout is then the capped prefix, never an unbounded buffer.
        run = self._bounded_run_api()
        code = ("import sys, time\n"
                "chunk = 'F' * (1024 * 1024)\n"
                "for _ in range(64):\n"
                "    try:\n"
                "        sys.stdout.write(chunk)\n"
                "        sys.stdout.flush()\n"
                "    except (BrokenPipeError, OSError):\n"
                "        pass\n"
                "time.sleep(30)\n")
        with self.assertRaises(subprocess.TimeoutExpired) as captured:
            run([sys.executable, "-c", code], timeout=2, spawner=subprocess.run)
        error = captured.exception
        self.assertIsInstance(error.stdout, bytes)
        self.assertLessEqual(len(error.stdout), sandbox.MAX_CHILD_CAPTURE_BYTES,
                             "the timeout payload must stay within the cap")
        self.assertTrue(error.stdout.startswith(b"F"))

    def test_silent_timeout_still_raises_with_empty_payload(self):
        # Contract: TimeoutExpired still raises; a child that produced
        # nothing carries the drained empty bytes (the drivers write "").
        run = self._bounded_run_api()
        with self.assertRaises(subprocess.TimeoutExpired) as captured:
            run([sys.executable, "-c", "import time; time.sleep(30)"],
                timeout=0.5, spawner=subprocess.run)
        self.assertEqual(captured.exception.stdout, b"")
        self.assertEqual(captured.exception.stderr, b"")


class GrandchildHeldSuccessPathPins(unittest.TestCase):
    """Round-r14 L1 F1: on normal child exit, a grandchild that inherited
    stdout or stderr keeps its pipe write end open past the drain join
    window, so the parked reader never writes captured[stream]. Previously
    the normal-exit path read captured.get(stream, b"") directly — silently
    discarding drained bytes (turning an honest salt-valid unittest pass
    into a false negative) and emitting no grandchild_held_pipe note —
    while only the TimeoutExpired path salvaged drained[stream] and noted
    the held stream. Both paths now salvage drained bytes when a reader is
    still alive and append _GRANDCHILD_HELD_NOTE to stderr; normal-EOF
    runs (reader finished before join) remain byte-identical with no note."""

    def _bounded_run_api(self):
        run = getattr(sandbox, "bounded_run", None)
        if run is None:
            self.fail("sandbox.bounded_run is missing")
        return run

    def _cleanup_pidfile(self, pidfile):
        if not pidfile.exists():
            return
        try:
            pid = int(pidfile.read_text(encoding="utf-8").strip())
        except (OSError, ValueError):
            return
        for sig in (signal.SIGTERM, signal.SIGKILL):
            try:
                os.kill(pid, sig)
            except OSError:
                return
            deadline = time.monotonic() + 1.0
            while time.monotonic() < deadline:
                try:
                    os.kill(pid, 0)
                except OSError:
                    return
                time.sleep(0.05)

    def _run_unittest_with_grandchild(self, *, hold_stream, failing=False,
                                      spawn_grandchild=True):
        run = self._bounded_run_api()
        self.assertIsNotNone(run)
        real_bounded = sandbox.bounded_run
        observed = {}

        def spying_bounded(*args, **kwargs):
            result = real_bounded(*args, **kwargs)
            observed["result"] = result
            return result

        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            root = base / "workspace"
            root.mkdir()
            pidfile = base / "grandchild.pid"
            setup_lines = []
            if spawn_grandchild:
                popen_kwargs = (
                    "stderr=subprocess.DEVNULL"
                    if hold_stream == "stdout"
                    else "stdout=subprocess.DEVNULL"
                )
                child_code = (
                    "import os, pathlib, time\n"
                    f"p = pathlib.Path({str(pidfile)!r})\n"
                    "tmp = p.with_suffix('.tmp')\n"
                    "tmp.write_text(str(os.getpid()), encoding='utf-8')\n"
                    "tmp.replace(p)\n"
                    "time.sleep(20)\n"
                )
                setup_lines.extend([
                    f"        pidfile = pathlib.Path({str(pidfile)!r})\n",
                    f"        child_code = {child_code!r}\n",
                    f"        subprocess.Popen([sys.executable, '-B', '-c', child_code], {popen_kwargs})\n",
                    "        deadline = time.monotonic() + 5.0\n",
                    "        while not pidfile.exists() and time.monotonic() < deadline:\n",
                    "            time.sleep(0.02)\n",
                    "        self.assertTrue(pidfile.exists(), 'grandchild did not start')\n",
                ])
            if hold_stream == "stderr":
                setup_lines.append(
                    "        sys.stderr.write('PARTIAL_STDERR_EVIDENCE\\n')\n")
                setup_lines.append("        sys.stderr.flush()\n")
            if failing:
                test_body = (
                    "        self.assertEqual(1, 2)\n")
            else:
                (root / "calculator.py").write_text(
                    "def discount(p, c):\n    return p * (100 - c) / 100\n")
                test_body = (
                    "        from calculator import discount\n"
                    "        self.assertEqual(discount(100, 20), 80)\n")
            test_src = (
                "import os, pathlib, subprocess, sys, time, unittest\n\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n"
                + "".join(setup_lines)
                + test_body
            )
            (root / "test_a.py").write_text(test_src)
            spawned_pidfile = False
            try:
                with patch.object(sandbox, "bounded_run", spying_bounded):
                    verdict = sandbox.run_unittest_bounded(
                        root, subprocess, timeout=15)
                spawned_pidfile = pidfile.exists()
            finally:
                self._cleanup_pidfile(pidfile)
            if spawn_grandchild:
                self.assertTrue(
                    spawned_pidfile,
                    "grandchild must have started and written its pidfile")
        return verdict, observed["result"]

    def test_grandchild_held_stdout_on_normal_exit_salvages_marker_and_note(self):
        verdict, result = self._run_unittest_with_grandchild(
            hold_stream="stdout", failing=False, spawn_grandchild=True)
        self.assertEqual(
            result.returncode, 0,
            "normal exit with a grandchild-held pipe keeps child exit 0")
        self.assertFalse(result.capture_exceeded)
        self.assertIsNone(result.capture_reason)
        lines = [line[len(sandbox.UNITTEST_MARKER):]
                 for line in result.stdout.splitlines()
                 if line.startswith(sandbox.UNITTEST_MARKER)]
        self.assertEqual(
            len(lines), 1,
            "drained stdout bytes must be salvaged when a grandchild holds "
            "stdout open past the join window (RED pre-fix: stdout empty)")
        summary = json.loads(lines[0])
        self.assertEqual(summary.get("ran"), 1)
        self.assertEqual(summary.get("failed"), 0)
        self.assertEqual(summary.get("errors"), 0)
        self.assertEqual(summary.get("unexpected_successes"), 0)
        self.assertIn(
            "grandchild_held_pipe", result.stderr,
            "normal-exit salvage must append the grandchild_held_pipe note "
            "(RED pre-fix: stderr empty)")
        self.assertIn(
            "(stdout)", result.stderr,
            "the note must name the grandchild-held stream")
        self.assertNotIn(
            "(stderr)", result.stderr,
            "stderr reached EOF cleanly and must not be listed as held")
        self.assertTrue(
            verdict,
            "salvaged salt-valid marker must preserve the honest passing "
            "verdict (RED pre-fix: false negative because stdout was empty)")
        # Normal-EOF control: same passing suite without a grandchild gets
        # no grandchild_held_pipe note and keeps exact normal behavior.
        ctrl_verdict, ctrl_result = self._run_unittest_with_grandchild(
            hold_stream="stdout", failing=False, spawn_grandchild=False)
        self.assertTrue(ctrl_verdict)
        self.assertEqual(ctrl_result.returncode, 0)
        self.assertNotIn(
            "grandchild_held_pipe", ctrl_result.stderr,
            "normal-EOF runs must never carry the grandchild_held_pipe note")

    def test_grandchild_held_stdout_failing_suite_still_fails_closed(self):
        verdict, result = self._run_unittest_with_grandchild(
            hold_stream="stdout", failing=True, spawn_grandchild=True)
        self.assertEqual(result.returncode, 0)
        lines = [line[len(sandbox.UNITTEST_MARKER):]
                 for line in result.stdout.splitlines()
                 if line.startswith(sandbox.UNITTEST_MARKER)]
        self.assertEqual(len(lines), 1)
        summary = json.loads(lines[0])
        self.assertEqual(summary.get("failed"), 1)
        self.assertIn("(stdout)", result.stderr)
        self.assertIn("grandchild_held_pipe", result.stderr)
        self.assertFalse(
            verdict,
            "a failing suite must still grade False from its salvaged marker")

    def test_grandchild_held_stderr_on_normal_exit_salvages_bytes_and_note(self):
        verdict, result = self._run_unittest_with_grandchild(
            hold_stream="stderr", failing=False, spawn_grandchild=True)
        self.assertEqual(result.returncode, 0)
        self.assertFalse(result.capture_exceeded)
        self.assertIn(
            sandbox.UNITTEST_MARKER, result.stdout,
            "stdout reached EOF cleanly and must keep its salt-valid marker")
        self.assertIn(
            "PARTIAL_STDERR_EVIDENCE", result.stderr,
            "drained stderr bytes must be salvaged when a grandchild holds "
            "stderr open past the join window (RED pre-fix: stderr empty)")
        self.assertIn(
            "(stderr)", result.stderr,
            "the note must name stderr as the grandchild-held stream")
        self.assertNotIn(
            "(stdout)", result.stderr,
            "stdout reached EOF cleanly and must not be listed as held")
        self.assertIn("grandchild_held_pipe", result.stderr)
        self.assertTrue(verdict)


if __name__ == "__main__":
    unittest.main()
