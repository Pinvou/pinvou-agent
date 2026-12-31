"""Round-7 fix-wave pins for the two evaluation drivers (lane P5).

Pin families (each proven RED against the un-fixed driver before its fix):

- agent-run capture cap: the two model-run spawn sites buffered the child's
  entire stdout/stderr unboundedly (class-closed with the round-6
  extra_api cap and P2-1's grading lanes); both sites now route through
  prompt_eval_sandbox.bounded_run, whose per-stream cap kills the flooding
  child (EPIPE) and surfaces the named reason child_output_exceeded_capture_cap
  in the stderr the receipt records, so a killed child flows to a FAILED
  receipt row instead of an unbounded parent buffer or a crash.
- prompts turn budget: a hand-tampered case.json with an absurd prompt count
  previously enumerated one real model call per prompt (per-character spend
  vector); both drivers now reject over-budget prompt lists before any
  model spend (MAX_PROMPT_COUNT).
- load_receipts identity typing: scenario/model_id/variant must be
  non-empty strings (hashability alone admitted type-skewed keys that
  silently re-ran real model turns on resume).
- resume request shape: saved["request"] must be an object with an integer
  timeout_secs before any use (bare TypeError/KeyError previously escaped
  even the CLI ValueError wrap).
- atomic write tmp hardening: the predictable <name>.write-tmp staging path
  followed a planted symlink out of the output directory; mkstemp staging
  does not.
- unknown --cases tokens are rendered with repr() so empty/whitespace
  tokens are visible in the rejection.

The capture-cap pins drive the real child processes through the real
driver path: they are the integration seam for sandbox.bounded_run (lane
P1 lands the shared implementation; the agreed contract fixes the
CompletedProcess-compatible return with capture_exceeded/capture_reason
and the fault-injection stdout passthrough of the proven
prompt_eval_extra_api._run_bounded source).
"""

import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch


SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))

import prompt_eval_sandbox as sandbox_module


def _load(name, filename):
    import importlib.util
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


suite_driver = _load("r7_caps_suite", "eval-prompt-suite.py")
community_driver = _load("r7_caps_community", "eval-prompt-community.py")

CAPTURE_REASON = "child_output_exceeded_capture_cap"

# A flooding "product binary": a valid report document padded past the
# agreed 8 MiB per-stream capture cap. Unbounded capture parses the whole
# document (the verdict is drawn from a flood — the harm); the bounded
# capture truncates mid-noise AND flags capture_exceeded, so the fixed
# drivers must fail the turn closed with the named reason instead.
FLOOD_CHILD_SOURCE = (
    "#!/usr/bin/env python3\n"
    "import json, sys\n"
    "report = {'status': 'completed', 'session_id': 's1', 'tool_events': [],\n"
    "          'assistant_text': 'ok', 'usage': None}\n"
    "report['noise'] = 'a' * (9 * 1024 * 1024)\n"
    "sys.stdout.write(json.dumps(report))\n"
    "sys.stdout.flush()\n"
)

COMMUNITY_SETTINGS = {"advanced": {"saved_models": [
    {"id": "fixture", "model": "no-provider", "base_url": "http://127.0.0.1:1"}]}}


def suite_args(root, cases="consult", repetitions=1):
    template = root / "template"
    template.mkdir(exist_ok=True)
    (template / "settings.json").write_text(json.dumps({"advanced": {
        "saved_models": [{"id": "fixture", "model": "no-provider"}]}}), encoding="utf-8")
    binary = root / "synthetic-binary"
    binary.write_text("not executed; spawn layer is stubbed or flooding", encoding="utf-8")
    return SimpleNamespace(output=root / "output", home_template=template,
                           model_id=["fixture"], binary=binary, variant="candidate",
                           cases=cases, repetitions=repetitions)


def community_args(root, cases="consult", repetitions=1):
    template = root / "template"
    template.mkdir(exist_ok=True)
    (template / "settings.json").write_text(json.dumps(COMMUNITY_SETTINGS), encoding="utf-8")
    binary = root / "synthetic-binary"
    binary.write_text("not executed; spawn layer is stubbed or flooding", encoding="utf-8")
    return SimpleNamespace(output=root / "out", home_template=template,
                           baseline=binary, candidate=binary, credential_cli=binary,
                           xvfb=binary, model_id="fixture", model_alias="fixture",
                           repetitions=repetitions, cases=cases)


@contextlib.contextmanager
def community_runtime(driver, binary=None):
    """Isolation/proxy stubs shared by every community driver test here.

    command() stays REAL unless the caller replaces it: the flood pins need
    the real spawn path to execute the flooding binary through the driver's
    model-call route."""
    proxy = SimpleNamespace(
        settings=json.loads(json.dumps(COMMUNITY_SETTINGS)), wire_shapes=[], close=Mock(),
        model_identity={"id": "fixture", "model": "no-provider", "preset": None,
                        "base_url": "http://127.0.0.1:1", "endpoint_mode": None,
                        "credential_ref": None})
    with patch.object(driver.sandbox, "self_test"), \
            patch.object(driver.sandbox, "isolation_available", return_value=True), \
            patch.object(driver, "ModelProxy", return_value=proxy), \
            contextlib.redirect_stdout(io.StringIO()):
        yield proxy


def flood_binary(root):
    binary = root / "flooding-binary"
    binary.write_text(FLOOD_CHILD_SOURCE, encoding="utf-8")
    binary.chmod(0o755)
    return binary


def scripted_report(**overrides):
    report = {"status": "completed", "session_id": "s1", "tool_events": [],
              "assistant_text": "ok", "usage": None}
    report.update(overrides)
    return report


class AgentRunCaptureCapPins(unittest.TestCase):
    """The two model-run spawn sites must route through the bounded capture
    runner: a flooding child dies fail-closed (EPIPE) and the named cap
    reason surfaces in the stderr the receipt records, with the turn
    landing as a FAILED host_error row — never an unbounded parent buffer,
    never a crash, never a verdict drawn from the truncated stream.

    Integration seam: these pins execute real children through the real
    driver path, so they pin sandbox.bounded_run's agreed contract
    (capture_exceeded/capture_reason on the returned CompletedProcess-
    compatible object) wherever it is provided."""

    def test_suite_flooding_child_fails_closed_with_named_reason(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root)
            args.binary = flood_binary(root)
            with contextlib.redirect_stdout(io.StringIO()):
                suite_driver.run(args)
            trial = args.output / "m0-r0-consult"
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 1, "the killed-child turn still lands a receipt row")
            row = rows[0]
            self.assertEqual(row["status"], "host_error",
                             "the truncated flood stream must not be trusted for verdicts")
            self.assertFalse(row["passed"])
            stderr_log = (trial / "stderr-0.log").read_text(encoding="utf-8")
            self.assertIn(CAPTURE_REASON, stderr_log,
                          "the named cap reason must surface in the recorded stderr")
            response = json.loads((trial / "response-0.json").read_text(encoding="utf-8"))
            self.assertEqual(response.get("status"), "host_error")
            self.assertNotIn("noise", response,
                             "the flood document must not survive into the response evidence")

    def test_community_flooding_child_fails_closed_with_named_reason(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root)
            binary = flood_binary(root)
            with community_runtime(community_driver) as _proxy, \
                    patch.object(community_driver.sandbox, "command",
                                 return_value=[str(binary)]):
                community_driver.run(args)
            trial = (args.output / "trials"
                     / f"trial-{community_driver.trial_id('baseline', 0, 'consult')}")
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 2, "the killed-child turn still lands a receipt row "
                                           "(community protocol pairs baseline/candidate)")
            for row in rows:
                self.assertEqual(row["status"], "host_error",
                                 "the truncated flood stream must not be trusted for verdicts")
                self.assertFalse(row["passed"])
            stderr_log = (trial / "stderr-0.log").read_text(encoding="utf-8")
            self.assertIn(CAPTURE_REASON, stderr_log,
                          "the named cap reason must surface in the recorded stderr")
            response = json.loads((trial / "response-0.json").read_text(encoding="utf-8"))
            self.assertEqual(response.get("status"), "host_error")

    def test_model_turn_spawn_env_semantics_are_preserved(self):
        # Integration guard for the agreed contract: the suite site keeps
        # passing its composed env (isolated PINVOU3_HOME), and the
        # community site keeps spawning bwrap under the minimal host env —
        # never the controller's full environment.
        recorded = {}

        def recording_spawn(argv, **kwargs):
            recorded["suite"] = kwargs.get("env")
            return SimpleNamespace(stdout=json.dumps(scripted_report()), stderr="",
                                   returncode=0)

        def community_recording_spawn(argv, **kwargs):
            recorded["community"] = kwargs.get("env")
            return SimpleNamespace(stdout=json.dumps(scripted_report()), stderr="",
                                   returncode=0)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root)
            with patch.object(subprocess, "run", side_effect=recording_spawn), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=recording_spawn, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite_driver.run(args)
        self.assertIsInstance(recorded["suite"], dict)
        self.assertIn("PINVOU3_HOME", recorded["suite"],
                      "the suite model turn must still run against the isolated home env")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root)
            with community_runtime(community_driver), \
                    patch.object(subprocess, "run",
                                 side_effect=community_recording_spawn), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=community_recording_spawn, create=True):
                community_driver.run(args)
        self.assertEqual(recorded["community"], sandbox_module.HOST_SPAWN_ENV,
                         "bwrap must be spawned with the minimal host env, never "
                         "the controller environment")


class PromptTurnBudgetCapPins(unittest.TestCase):
    """Hand-tampered case.json prompts must be rejected before any model
    spend once the list exceeds MAX_PROMPT_COUNT (patched small here; the
    shipped constant is 1_000_000, mirroring the summarizers'
    MAX_RECEIPT_TURN)."""

    def _suite_case_fixture(self, output, prompts):
        trial = output / "m0-r0-consult"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps(
            {"request": {"workspace": str(trial / "primary"), "timeout_secs": 180},
             "prompts": prompts, "before": "", "snapshot": {}}), encoding="utf-8")

    def _community_case_fixture(self, output, variant, prompts, request=None,
                                with_settings=True):
        trial = output / "trials" / f"trial-{community_driver.trial_id(variant, 0, 'consult')}"
        trial.mkdir(parents=True)
        (trial / "primary").mkdir()
        if request is None:
            request = {"workspace": str(trial / "primary"), "timeout_secs": 180}
        (trial / "case.json").write_text(json.dumps(
            {"request": request,
             "prompts": prompts, "before": "", "snapshot": {}}), encoding="utf-8")
        if with_settings:
            # The base driver refreshes the isolated settings before its
            # first resumed turn; a readable file lets the RED run walk
            # past the refresh and proceed to spend (the RED shape), while
            # the fixed driver rejects the budget before the refresh.
            home = trial / "home"
            home.mkdir()
            (home / "settings.json").write_text(json.dumps(COMMUNITY_SETTINGS),
                                                encoding="utf-8")

    def _stubbed_spawn(self, calls):
        def recording_spawn(argv, **kwargs):
            calls.append(argv)
            return SimpleNamespace(stdout=json.dumps(scripted_report()), stderr="",
                                   returncode=0)
        return recording_spawn

    def test_suite_rejects_over_budget_prompts_before_any_model_spend(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root)
            self._suite_case_fixture(args.output, ["p1", "p2", "p3"])
            calls = []
            with patch.object(subprocess, "run",
                              side_effect=self._stubbed_spawn(calls)), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=self._stubbed_spawn(calls), create=True), \
                    patch.object(suite_driver, "MAX_PROMPT_COUNT", 2, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaisesRegex(
                        ValueError,
                        r"case\.json prompts exceed the turn budget \(3 > 2\)"):
                    suite_driver.run(args)
            self.assertEqual(calls, [],
                             "an over-budget prompt list must be rejected before any model spend")

    def test_community_rejects_over_budget_prompts_before_any_model_spend(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root)
            self._community_case_fixture(args.output, "baseline", ["p1", "p2", "p3"])
            calls = []
            with patch.object(subprocess, "run",
                              side_effect=self._stubbed_spawn(calls)), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=self._stubbed_spawn(calls), create=True), \
                    patch.object(community_driver, "MAX_PROMPT_COUNT", 2, create=True), \
                    community_runtime(community_driver):
                with self.assertRaisesRegex(
                        ValueError,
                        r"case\.json prompts exceed the turn budget \(3 > 2\)"):
                    community_driver.run(args)
            self.assertEqual(calls, [],
                             "an over-budget prompt list must be rejected before any model spend")

    def test_shipped_turn_budget_constant_matches_the_summarizer_cap(self):
        # The spend-side cap mirrors the summarizer reader's MAX_RECEIPT_TURN
        # (1e6): a receipt row can never reference a turn the plan could not
        # have produced without tripping the driver-side budget first.
        self.assertEqual(suite_driver.MAX_PROMPT_COUNT, 1_000_000)
        self.assertEqual(community_driver.MAX_PROMPT_COUNT, 1_000_000)


class ReceiptIdentityTypingPins(unittest.TestCase):
    """Hashability alone admitted type-skewed identity keys: a resumed int
    scenario would silently re-run real model turns (spend)."""

    def _receipt(self, **overrides):
        row = {"variant": "candidate", "model_id": "fixture", "model": "no-provider",
               "repetition": 0, "scenario": "consult", "turn": 0}
        row.update(overrides)
        return row

    def test_type_skewed_identity_fields_are_named_at_load_time(self):
        for field, bad_value in (("scenario", 42), ("model_id", 42),
                                 ("variant", ""), ("variant", None),
                                 ("scenario", 5)):
            with self.subTest(field=field, bad_value=bad_value), \
                    tempfile.TemporaryDirectory() as directory:
                receipt = Path(directory) / "results.jsonl"
                receipt.write_text(json.dumps(self._receipt(**{field: bad_value})) + "\n",
                                   encoding="utf-8")
                with self.assertRaisesRegex(
                        ValueError,
                        rf"receipt row {field} must be a non-empty string"):
                    suite_driver.load_receipts(receipt)

    def test_well_typed_identity_rows_still_load(self):
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            receipt.write_text(json.dumps(self._receipt()) + "\n", encoding="utf-8")
            self.assertEqual(len(suite_driver.load_receipts(receipt)), 1)


class ResumeRequestShapePins(unittest.TestCase):
    """saved["request"] must be an object with an integer timeout_secs
    before any use: 42/"180" previously died as a bare TypeError (outside
    even the CLI ValueError wrap) and a missing key as a bare KeyError."""

    def _suite_case_fixture(self, output, request):
        trial = output / "m0-r0-consult"
        trial.mkdir(parents=True)
        (trial / "case.json").write_text(json.dumps(
            {"request": request, "prompts": ["p1"], "before": "", "snapshot": {}}),
            encoding="utf-8")

    def _community_case_fixture(self, output, variant, request):
        trial = output / "trials" / f"trial-{community_driver.trial_id(variant, 0, 'consult')}"
        trial.mkdir(parents=True)
        (trial / "primary").mkdir()
        (trial / "case.json").write_text(json.dumps(
            {"request": request, "prompts": ["p1"], "before": "", "snapshot": {}}),
            encoding="utf-8")

    def test_suite_tampered_request_is_a_named_pre_spend_rejection(self):
        for request in (42, "180", {"timeout_secs": "180"}, {}):
            with self.subTest(request=request), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                args = suite_args(root)
                self._suite_case_fixture(args.output, request)
                with patch.object(subprocess, "run",
                                  side_effect=AssertionError("model spend before validation")), \
                        patch.object(sandbox_module, "bounded_run",
                                     side_effect=AssertionError("model spend before validation"),
                                     create=True):
                    with self.assertRaisesRegex(
                            ValueError, r"case\.json request"):
                        suite_driver.run(args)

    def test_suite_main_wrap_covers_the_named_request_rejection(self):
        # The ValueError->SystemExit wrap now also catches TypeError (family
        # convention): a type-skewed request must exit as one named line,
        # not a bare traceback.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root)
            self._suite_case_fixture(args.output, 42)
            with patch.object(sandbox_module, "isolation_available",
                              return_value=False):
                with self.assertRaises(SystemExit) as exited:
                    suite_driver.main([
                        "--binary", str(args.binary), "--home-template",
                        str(args.home_template), "--model-id", "fixture",
                        "--variant", "candidate", "--output", str(args.output),
                        "--cases", "consult", "--repetitions", "1",
                        "--allow-unsandboxed-verifier"])
            self.assertIn("case.json request", str(exited.exception))

    def test_community_tampered_request_is_a_named_pre_spend_rejection(self):
        for request in (42, {"timeout_secs": "180"}):
            with self.subTest(request=request), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                args = community_args(root)
                self._community_case_fixture(args.output, "baseline", request)
                # A readable isolated settings file is present so the base
                # driver walks past its settings refresh and dies at the
                # un-validated request use (that IS the RED shape).
                home = (args.output / "trials"
                        / f"trial-{community_driver.trial_id('baseline', 0, 'consult')}"
                        / "home")
                home.mkdir(parents=True)
                (home / "settings.json").write_text(json.dumps(COMMUNITY_SETTINGS),
                                                    encoding="utf-8")
                with patch.object(subprocess, "run",
                                  side_effect=AssertionError("model spend before validation")), \
                        patch.object(sandbox_module, "bounded_run",
                                     side_effect=AssertionError("model spend before validation"),
                                     create=True), \
                        community_runtime(community_driver):
                    with self.assertRaisesRegex(ValueError, r"case\.json request"):
                        community_driver.run(args)


class AtomicWriteSymlinkPins(unittest.TestCase):
    """The predictable <name>.write-tmp staging path followed a planted
    symlink: write() must stage through an unpredictable mkstemp file and
    never write through an attacker-planted link."""

    def test_planted_tmp_symlink_is_not_followed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            outside = root / "outside"
            outside.mkdir()
            victim = outside / "victim.txt"
            victim.write_text("VICTIM", encoding="utf-8")
            target = root / "manifest.json"
            target.write_text("ORIGINAL", encoding="utf-8")
            os.symlink(victim, target.with_name(target.name + ".write-tmp"))
            suite_driver.write(target, "NEW CONTENT")
            self.assertEqual(victim.read_text(encoding="utf-8"), "VICTIM",
                             "the planted symlink must not be followed")
            self.assertFalse(target.is_symlink(),
                             "the target must end as a regular file, not the moved link")
            self.assertEqual(target.read_text(encoding="utf-8"), "NEW CONTENT")


class UnknownCasesTokenReprPins(unittest.TestCase):
    """Empty/whitespace --cases tokens must stay visible in the rejection."""

    def test_suite_renders_unknown_tokens_with_repr(self):
        with tempfile.TemporaryDirectory() as directory:
            args = suite_args(Path(directory), cases="consult,")
            with self.assertRaisesRegex(ValueError, r"unknown scenario\(s\): ''"):
                suite_driver.run(args)

    def test_community_renders_unknown_tokens_with_repr(self):
        with tempfile.TemporaryDirectory() as directory:
            args = community_args(Path(directory), cases="consult,")
            with community_runtime(community_driver):
                with self.assertRaisesRegex(ValueError, r"unknown case\(s\): ''"):
                    community_driver.run(args)


class ModelTurnSpawnRoutingPins(unittest.TestCase):
    """The two model-run sites must spawn plain, never through the trusted gate.

    bounded_run defaults to the VerifierSubprocess trusted gate, which
    rejects any argv whose argv[0] is not sys.executable ("unsandboxed host
    execution requires trusted_host_tool=True"). The suite site spawns the
    model binary and the community site spawns sandbox.command()'s bwrap
    argv — both would Runtime error mid-turn if the explicit
    spawner=sandbox._spawn_plain routing were dropped. This pin fails loud
    on exactly that regression: the gate raises for non-sys.executable argv
    only, so legitimate verifier children in the same driver run still
    exercise the real gate.
    """

    def test_suite_model_turn_bypasses_the_trusted_verifier_gate(self):
        real_gate_run = sandbox_module.VerifierSubprocess.run

        def gate_rejects_model_argv(argv, **kwargs):
            if argv and argv[0] != sys.executable:
                raise AssertionError("model turn routed into the trusted verifier gate")
            return real_gate_run(argv, **kwargs)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root)
            args.binary = flood_binary(root)
            with patch.object(sandbox_module.VerifierSubprocess, "run",
                              side_effect=gate_rejects_model_argv), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite_driver.run(args)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 1, "the turn still lands a receipt row")
            self.assertEqual(rows[0]["status"], "host_error",
                             "the flood must fail closed via the cap, not crash on routing")

    def test_community_model_turn_bypasses_the_trusted_verifier_gate(self):
        real_gate_run = sandbox_module.VerifierSubprocess.run

        def gate_rejects_model_argv(argv, **kwargs):
            if argv and argv[0] != sys.executable:
                raise AssertionError("model turn routed into the trusted verifier gate")
            return real_gate_run(argv, **kwargs)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root)
            binary = flood_binary(root)
            with patch.object(sandbox_module.VerifierSubprocess, "run",
                              side_effect=gate_rejects_model_argv), \
                    community_runtime(community_driver) as _proxy, \
                    patch.object(community_driver.sandbox, "command",
                                 return_value=[str(binary)]):
                community_driver.run(args)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 2, "the community protocol still pairs both rows")
            for row in rows:
                self.assertEqual(row["status"], "host_error",
                                 "the flood must fail closed via the cap, not crash on routing")


if __name__ == "__main__":
    unittest.main()
