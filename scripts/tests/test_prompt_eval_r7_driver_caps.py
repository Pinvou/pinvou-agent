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
import traceback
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

    def test_suite_allows_prompts_at_exact_budget_cap(self):
        # L8 F2 honest boundary leg: exactly MAX_PROMPT_COUNT prompts must pass
        # validation and proceed to spend (kills `>` -> `>=` at
        # eval-prompt-suite.py:978).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root)
            self._suite_case_fixture(args.output, ["p1", "p2"])
            calls = []
            with patch.object(subprocess, "run",
                              side_effect=self._stubbed_spawn(calls)), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=self._stubbed_spawn(calls), create=True), \
                    patch.object(suite_driver, "MAX_PROMPT_COUNT", 2, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite_driver.run(args)
            self.assertEqual(
                len(calls), 2,
                "a prompt list at the exact budget cap (2 == 2) must pass "
                "validation and proceed to spend")
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual([row["turn"] for row in rows], [0, 1])
            self.assertTrue(all(row["status"] == "completed" for row in rows))

    def test_community_allows_prompts_at_exact_budget_cap(self):
        # L8 F2 honest boundary leg: exactly MAX_PROMPT_COUNT prompts must pass
        # validation and proceed to spend (kills `>` -> `>=` at
        # eval-prompt-community.py:374).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root)
            self._community_case_fixture(args.output, "baseline", ["p1", "p2"])
            calls = []
            with patch.object(subprocess, "run",
                              side_effect=self._stubbed_spawn(calls)), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=self._stubbed_spawn(calls), create=True), \
                    patch.object(community_driver, "MAX_PROMPT_COUNT", 2, create=True), \
                    community_runtime(community_driver):
                community_driver.run(args)
            self.assertEqual(
                len(calls), 3,
                "an at-cap baseline prompt list (2 == 2) must pass validation "
                "and proceed to spend (2 baseline turns + 1 candidate turn)")
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            baseline_turns = [row["turn"] for row in rows
                              if row["variant"] == "baseline"]
            candidate_turns = [row["turn"] for row in rows
                               if row["variant"] == "candidate"]
            self.assertEqual(baseline_turns, [0, 1])
            self.assertEqual(candidate_turns, [0])
            self.assertTrue(all(row["status"] == "completed" for row in rows))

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
        # The CLI wrap catches (TypeError, ValueError, KeyError) (family
        # convention): both a ValueError (non-object case.json request) and a
        # real TypeError (type-skewed home-template settings.json model id)
        # must exit as one named "eval-prompt-suite: ..." SystemExit line,
        # not a bare traceback (L8 F3: kills reverting the wrap to
        # ValueError-only).
        original_subprocess = suite_driver.subprocess
        try:
            def main_argv(args):
                return [
                    "--binary", str(args.binary), "--home-template",
                    str(args.home_template), "--model-id", "fixture",
                    "--variant", "candidate", "--output", str(args.output),
                    "--cases", "consult", "--repetitions", "1",
                    "--allow-unsandboxed-verifier"]

            spend_guard = AssertionError("model spend before validation")
            with self.subTest("value_error_request"), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                args = suite_args(root)
                self._suite_case_fixture(args.output, 42)
                with patch.object(sandbox_module, "isolation_available",
                                  return_value=False), \
                        patch.object(subprocess, "run", side_effect=spend_guard), \
                        patch.object(sandbox_module, "bounded_run",
                                     side_effect=spend_guard, create=True), \
                        contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit) as exited:
                        suite_driver.main(main_argv(args))
                self.assertTrue(
                    str(exited.exception).startswith("eval-prompt-suite:"))
                self.assertIn("case.json request", str(exited.exception))
                self.assertIsInstance(exited.exception.__cause__, ValueError)

            with self.subTest("type_error_settings"), \
                    tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                args = suite_args(root)
                # Type-skewed persisted settings.json (unhashable list id)
                # raises a genuine TypeError inside run() before any spend;
                # main() must wrap it into the same named SystemExit.
                (args.home_template / "settings.json").write_text(
                    json.dumps({"advanced": {"saved_models": [
                        {"id": ["unhashable"], "model": "no-provider"}]}}),
                    encoding="utf-8")
                with patch.object(sandbox_module, "isolation_available",
                                  return_value=False), \
                        patch.object(subprocess, "run", side_effect=spend_guard), \
                        patch.object(sandbox_module, "bounded_run",
                                     side_effect=spend_guard, create=True), \
                        contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit) as exited:
                        suite_driver.main(main_argv(args))
                self.assertTrue(
                    str(exited.exception).startswith("eval-prompt-suite:"))
                self.assertIn("unhashable", str(exited.exception))
                self.assertIsInstance(exited.exception.__cause__, TypeError)
        finally:
            suite_driver.subprocess = original_subprocess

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


class FallbackVerifierCaptureCapPins(unittest.TestCase):
    """Round-r8 P2-1: the --allow-unsandboxed-verifier fallback left the
    grading lane's child capture uncapped. main() swapped subprocess to the
    plain stdlib module and run_unittest_bounded spawned every non-
    VerifierSubprocess runner with bare runner.run(capture_output=True): a
    flooding workspace graded tests_pass True while the parent buffered the
    whole flood (sealed: 48 MiB flood -> +144 MiB parent VmHWM through the
    real driver path; the same flood through the sandboxed lane trips the
    cap at +17 MiB). Non-VerifierSubprocess runners now route through
    sandbox.bounded_run (the runner's own run as spawner), so the flood dies
    on the 8 MiB per-stream cap and the verdict fails closed; honest
    fallback-lane workloads still pass, and the sandboxed VerifierSubprocess
    lane is unchanged."""

    FIX_STUB_BODY = (
        "import json, pathlib, sys\n"
        "request = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding='utf-8'))\n"
        "primary = pathlib.Path(request['workspace'])\n"
        "(primary / 'calculator.py').write_text(\n"
        "    'def discount(price, percent):\\n"
        "    return price * (100 - percent) / 100\\n', encoding='utf-8')\n")

    FLOOD_STUB = ("#!/usr/bin/env python3\n" + FIX_STUB_BODY +
                  "(primary / 'test_flood.py').write_text(\n"
                  "    'import sys, unittest\\n'\n"
                  "    'class Flood(unittest.TestCase):\\n'\n"
                  "    '    def test_honest_but_flooding(self):\\n'\n"
                  "    \"        chunk = 'X' * (1024 * 1024)\\n\"\n"
                  "    '        for _ in range(48):\\n'\n"
                  "    '            sys.stdout.write(chunk)\\n'\n"
                  "    '        sys.stdout.flush()\\n'\n"
                  "    '        self.assertEqual(1 + 1, 2)\\n', encoding='utf-8')\n"
                  "print(json.dumps({'status': 'completed', 'session_id': 's1',"
                  " 'tool_events': []}))\n")

    HONEST_STUB = ("#!/usr/bin/env python3\n" + FIX_STUB_BODY +
                   "print(json.dumps({'status': 'completed', 'session_id': 's1',"
                   " 'tool_events': []}))\n")

    def _vmhwm_kib(self):
        try:
            with open("/proc/self/status") as handle:
                for line in handle:
                    if line.startswith("VmHWM:"):
                        return int(line.split()[1])
        except OSError:
            pass
        return None

    def _drive_main(self, root, stub_source, fallback):
        template = root / "template"
        template.mkdir(exist_ok=True)
        (template / "settings.json").write_text(json.dumps({"advanced": {
            "saved_models": [{"id": "fixture", "model": "no-provider"}]}}),
            encoding="utf-8")
        binary = root / "stub-model"
        binary.write_text(stub_source, encoding="utf-8")
        binary.chmod(0o755)
        out = root / "output"
        before = self._vmhwm_kib()
        argv = ["--binary", str(binary), "--home-template", str(template),
                "--model-id", "fixture", "--variant", "candidate",
                "--output", str(out), "--cases", "code_fix", "--repetitions", "1"]
        if fallback:
            argv.append("--allow-unsandboxed-verifier")
        guard = (patch.object(sandbox_module, "isolation_available",
                              return_value=False)
                 if fallback else patch.object(sandbox_module, "self_test"))
        with guard, contextlib.redirect_stdout(io.StringIO()):
            suite_driver.main(argv)
        rows = suite_driver.load_receipts(out / "results.jsonl")
        peak = self._vmhwm_kib()
        delta = None if before is None or peak is None else (peak - before) // 1024
        return rows, delta

    def test_fallback_lane_flood_fails_closed_with_bounded_parent_rss(self):
        # The REAL fallback lane: patched isolation_available=False plus
        # --allow-unsandboxed-verifier (the oracles patched-main shape), the
        # flooding model stub writes an honest fix plus a 48 MiB stdout
        # flood. RED pre-fix: the plain stdlib runner buffered the flood
        # unboundedly, the honest suite passed, tests_pass graded True.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows, peak_delta_mib = self._drive_main(root, self.FLOOD_STUB,
                                                    fallback=True)
            self.assertEqual(len(rows), 1, "the turn still lands a receipt row")
            self.assertIs(
                rows[0]["checks"].get("tests_pass"), False,
                "a flooding fallback-lane workspace must fail closed "
                "(RED pre-fix: tests_pass True - the flood was buffered "
                "unboundedly by the plain stdlib runner)")
            self.assertFalse(rows[0]["passed"])
            if peak_delta_mib is not None:
                self.assertLess(
                    peak_delta_mib, 40,
                    "parent RSS must stay bounded by the capture cap "
                    "(RED pre-fix: +144 MiB VmHWM for the 48 MiB flood)")

    def test_fallback_lane_honest_workload_still_passes(self):
        # Function control: the capped routing must keep grading honest
        # fallback-lane fixes as tests_pass True.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows, _peak = self._drive_main(root, self.HONEST_STUB, fallback=True)
            self.assertEqual(len(rows), 1)
            self.assertIs(rows[0]["checks"].get("tests_pass"), True,
                          "honest fallback-lane workloads must keep passing")

    def test_sandboxed_lane_control_stays_fail_closed(self):
        # The sandboxed VerifierSubprocess lane is untouched by the routing
        # change; its flood behavior must stay fail-closed.
        if not sandbox_module.isolation_available():
            self.skipTest("real sandboxed verdict lane requires bubblewrap "
                          "(the cap is pinned host-independently by the "
                          "fallback-lane pins above)")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            rows, peak_delta_mib = self._drive_main(root, self.FLOOD_STUB,
                                                    fallback=False)
            self.assertEqual(len(rows), 1)
            self.assertIs(rows[0]["checks"].get("tests_pass"), False,
                          "the sandboxed lane's flood control must stay "
                          "fail-closed (unchanged by this fix)")
            if peak_delta_mib is not None:
                self.assertLess(peak_delta_mib, 40)

    def test_plain_runner_verdict_routing_goes_through_the_cap(self):
        # Unit-level routing pin (no bubblewrap needed): run_unittest_bounded
        # with the plain stdlib module as runner must reach the same cap the
        # sandboxed lane has. RED pre-fix: verdict True on the flood.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text(
                "def discount(price, percent):\n"
                "    return price * (100 - percent) / 100\n")
            (root / "test_flood.py").write_text(
                "import sys, unittest\n\n"
                "class Flood(unittest.TestCase):\n"
                "    def test_flood_stdout(self):\n"
                "        chunk = 'X' * (1024 * 1024)\n"
                "        for _ in range(48):\n"
                "            sys.stdout.write(chunk)\n"
                "        sys.stdout.flush()\n"
                "        self.assertEqual(1 + 1, 2)\n")
            verdict = sandbox_module.run_unittest_bounded(
                root, subprocess, timeout=30)
        self.assertFalse(
            verdict,
            "a flooding workspace must fail the plain-runner unittest "
            "verdict closed (RED pre-fix: verdict True - unbounded "
            "capture_output buffering)")

    def test_plain_runner_honest_verdict_still_true(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "calculator.py").write_text(
                "def discount(price, percent):\n"
                "    return price * (100 - percent) / 100\n")
            (root / "test_a.py").write_text(
                "import unittest\nfrom calculator import discount\n\n"
                "class T(unittest.TestCase):\n"
                "    def test_a(self):\n"
                "        self.assertEqual(discount(100, 20), 80)\n")
            verdict = sandbox_module.run_unittest_bounded(
                root, subprocess, timeout=15)
        self.assertTrue(verdict,
                        "honest plain-runner workloads must keep passing")


class TornTailRepairStagingPins(unittest.TestCase):
    """Round-r8 P3: the load_receipts torn-tail repair kept the twin of the
    write() staging hole - the predictable results.jsonl.incomplete-tail
    evidence name was opened append-mode (a planted symlink received the
    torn bytes) and results.jsonl.repair-tmp was written through plain
    write_bytes (a planted symlink was truncated to the repaired prefix).
    The evidence name is preserved (downstream reads it by convention) and
    now opens with O_NOFOLLOW + fstat fail-closed; the repair staging moved
    to same-dir mkstemp + os.replace. Planted links are never followed:
    victims stay intact, the tail leg refuses named, the staging leg
    repairs safely."""

    def test_planted_incomplete_tail_symlink_is_not_followed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            outside = root / "outside"
            outside.mkdir()
            victim = outside / "victim_tail.txt"
            victim.write_bytes(b"VICTIM_TAIL")
            receipt = root / "results.jsonl"
            receipt.write_bytes(b'{"turn":0}\n{"turn":')
            os.symlink(victim, receipt.with_name(receipt.name + ".incomplete-tail"))
            with self.assertRaisesRegex(ValueError, r"incomplete-tail.*non-regular"):
                suite_driver.load_receipts(receipt)
            self.assertEqual(victim.read_bytes(), b"VICTIM_TAIL",
                             "the planted symlink must not be followed "
                             "(RED pre-fix: the torn tail bytes were appended "
                             "to the victim)")
            self.assertEqual(receipt.read_bytes(), b'{"turn":0}\n{"turn":',
                             "a refused repair must leave the receipt untouched")

    def test_planted_repair_tmp_symlink_is_not_followed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            outside = root / "outside"
            outside.mkdir()
            victim = outside / "victim_repair.txt"
            victim.write_bytes(b"VICTIM_REPAIR")
            receipt = root / "results.jsonl"
            receipt.write_bytes(b'{"turn":0}\n{"turn":')
            os.symlink(victim, receipt.with_name(receipt.name + ".repair-tmp"))
            rows = suite_driver.load_receipts(receipt)
            self.assertEqual(rows, [{"turn": 0}])
            self.assertEqual(victim.read_bytes(), b"VICTIM_REPAIR",
                             "the planted .repair-tmp symlink must not be "
                             "followed (RED pre-fix: the victim was truncated "
                             "to the repaired prefix bytes)")
            self.assertEqual(receipt.read_bytes(), b'{"turn":0}\n',
                             "the repair still lands on the receipt")

    def test_clean_torn_tail_repair_preserves_evidence_bytes(self):
        # Function control: the exact-name evidence convention keeps working
        # (the oracles resume pin asserts this shape; repeated here next to
        # the hardened legs).
        with tempfile.TemporaryDirectory() as directory:
            receipt = Path(directory) / "results.jsonl"
            receipt.write_bytes(b'{"turn":0}\n{"turn":')
            self.assertEqual(suite_driver.load_receipts(receipt), [{"turn": 0}])
            self.assertEqual(receipt.read_bytes(), b'{"turn":0}\n')
            tail = receipt.with_name(receipt.name + ".incomplete-tail")
            self.assertFalse(tail.is_symlink(),
                             "the evidence entry must be a regular file")
            self.assertEqual(tail.read_bytes(), b'{"turn":')


class ManifestRunIdTypePins(unittest.TestCase):
    """Round-r8 P3: a truthy non-string run_id (42) in a hand-edited run
    manifest was adopted verbatim (`run_id or mint`), so a resume with a
    lost receipt re-burned the whole remaining plan under the int identity
    and the int-stamped receipt rows then wedged the next load_receipts
    (spend-then-wedge). Adoption now enforces the receipt-row predicate -
    non-empty string or null - with a named pre-spend rejection."""

    RESUME_STUB = (
        "#!/usr/bin/env python3\n"
        "import json, pathlib, sys\n"
        "request_path = pathlib.Path(sys.argv[1])\n"
        "(request_path.parent / 'model_called').open('a').write('x\\n')\n"
        "print(json.dumps({'status': 'completed', 'session_id': 's1',"
        " 'tool_events': [], 'assistant_text': 'ok'}))\n")

    def _prepared_args(self, root):
        template = root / "template"
        template.mkdir(exist_ok=True)
        (template / "settings.json").write_text(json.dumps({"advanced": {
            "saved_models": [{"id": "fixture", "model": "no-provider"}]}}),
            encoding="utf-8")
        binary = root / "stub-model"
        binary.write_text(self.RESUME_STUB, encoding="utf-8")
        binary.chmod(0o755)
        return SimpleNamespace(output=root / "output", home_template=template,
                               model_id=["fixture"], binary=binary,
                               variant="candidate", cases="consult",
                               repetitions=1)

    def _run_once(self, args):
        with contextlib.redirect_stdout(io.StringIO()):
            suite_driver.run(args)

    def _model_calls(self, args):
        marker = args.output / "m0-r0-consult" / "model_called"
        return marker.read_text(encoding="utf-8").count("x") if marker.exists() else 0

    def test_tampered_int_run_id_is_a_named_pre_spend_rejection(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self._prepared_args(Path(directory))
            self._run_once(args)
            self.assertEqual(self._model_calls(args), 1)
            manifest_file = args.output / "manifest.json"
            manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
            manifest["run_id"] = 42
            manifest_file.write_text(json.dumps(manifest), encoding="utf-8")
            (args.output / "results.jsonl").unlink()
            spend = AssertionError("model spend before validation")
            with patch.object(subprocess, "run", side_effect=spend), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=spend, create=True):
                with self.assertRaisesRegex(
                        ValueError,
                        r"run manifest run_id must be a non-empty string or null "
                        r"\(got 42\)"):
                    self._run_once(args)
            self.assertEqual(self._model_calls(args), 1,
                             "the tampered identity must be rejected before "
                             "any model spend (RED pre-fix: the turn re-ran "
                             "under run_id 42 and the int-stamped receipt "
                             "wedged the next load_receipts)")
            self.assertFalse((args.output / "results.jsonl").exists(),
                             "no receipt may be recreated by the rejection")

    def test_legit_string_run_id_resume_keeps_reusing_the_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self._prepared_args(Path(directory))
            self._run_once(args)
            manifest = json.loads((args.output / "manifest.json").read_text(
                encoding="utf-8"))
            self._run_once(args)
            self.assertEqual(self._model_calls(args), 1,
                             "an untampered resume must keep skipping the "
                             "recorded turn (no re-spend)")
            self.assertEqual(
                json.loads((args.output / "manifest.json").read_text(
                    encoding="utf-8"))["run_id"],
                manifest["run_id"],
                "the persisted run identity must be reused verbatim")

    def test_null_run_id_adoption_still_mints_a_fresh_generation(self):
        with tempfile.TemporaryDirectory() as directory:
            args = self._prepared_args(Path(directory))
            self._run_once(args)
            manifest_file = args.output / "manifest.json"
            manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
            manifest["run_id"] = None
            manifest_file.write_text(json.dumps(manifest), encoding="utf-8")
            (args.output / "results.jsonl").unlink()
            self._run_once(args)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 1)
            self.assertIsInstance(rows[0]["run_id"], str,
                                  "null stays legal at adoption: a fresh "
                                  "string identity is minted")
            self.assertNotEqual(rows[0]["run_id"], manifest["run_id"])

    def test_community_tampered_int_run_id_is_a_named_pre_spend_rejection(self):
        # r13 review P3: the community driver adopted a truthy non-string
        # run_id verbatim (`stored.get("run_id") or mint`); with an empty
        # results.jsonl a hand-edited `run_id: 42` re-burned the whole plan
        # under identity 42 and the int-stamped rows then wedged the next
        # load_receipts (spend-then-wedge). Mirrors the suite guard's
        # non-empty-string-or-null predicate with a named pre-spend
        # rejection.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root)
            calls = []

            def counting_model(argv, **kwargs):
                calls.append(argv)
                return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                       stderr="", returncode=0)

            with community_runtime(community_driver), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=counting_model, create=True):
                community_driver.run(args)
            self.assertEqual(len(calls), 2,
                             "the paired baseline/candidate trials are paid once")
            manifest_file = args.output / "manifest.json"
            manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
            manifest["run_id"] = 42
            manifest_file.write_text(json.dumps(manifest), encoding="utf-8")
            (args.output / "results.jsonl").unlink()
            spend = AssertionError("model spend before validation")
            with community_runtime(community_driver), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=spend, create=True):
                with contextlib.redirect_stdout(io.StringIO()):
                    with self.assertRaisesRegex(
                            ValueError,
                            r"run manifest run_id must be a non-empty string or null "
                            r"\(got 42\)"):
                        community_driver.run(args)
            self.assertEqual(len(calls), 2,
                             "the tampered identity must be rejected before "
                             "any model spend (RED pre-fix: the plan re-ran "
                             "under run_id 42 and the int-stamped rows "
                             "wedged the next load_receipts)")
            self.assertFalse((args.output / "results.jsonl").exists(),
                             "no receipt may be recreated by the rejection")


class SuitePostSpendContainedRowPins(unittest.TestCase):
    """P2-3 (r13 seal): the suite's post-spend I/O window (the stdout/
    response/stderr writes through checks_for's per-turn snapshot
    report-turn-N.json) was unguarded: one OSError escaped run() with NO
    receipt row, and resume re-sent the already-PAID turn (the done set is
    built from receipts only). A post-spend I/O failure must now land a
    recoverable contained receipt row so the receipt append + done.add
    still run and resume skips the turn (no re-pay).

    Cross-lane contract (lane R2's audit floor; quoted verbatim): a
    contained receipt row is one whose `checks` dict CONTAINS the key
    `grade_contained` (value False) alongside `completed: False` and
    `turn_trace_available` (bool); it may lack every scenario-specific
    grader key. The audit floors such rows to {completed,
    turn_trace_available} and skips scenario recompute."""

    ARTIFACT_TRIAL = "m0-r0-artifact"

    def _faulted_artifact_run(self, root, calls):
        args = suite_args(root, cases="artifact", repetitions=1)

        def counting_model(argv, **kwargs):
            calls.append(argv)
            return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                   stderr="", returncode=0)

        real_write = suite_driver.write

        def faulting_write(path, text):
            if Path(path).name == "report-turn-1.json":
                raise OSError("injected report-turn-1.json write fault")
            return real_write(path, text)

        with patch.object(sandbox_module, "bounded_run",
                          side_effect=counting_model, create=True), \
                patch.object(suite_driver, "write", faulting_write), \
                contextlib.redirect_stdout(io.StringIO()):
            suite_driver.run(args)
        return args

    def test_snapshot_write_fault_lands_contained_row_without_repay(self):
        # The seal's prong 1: an injected OSError at the checks_for snapshot
        # write (report-turn-1.json) AFTER the response saved must not crash
        # the run; turn 1 must still land a receipt row.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []
            args = self._faulted_artifact_run(root, calls)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual([row["turn"] for row in rows], [0, 1],
                             "both paid turns must land receipt rows "
                             "(RED pre-fix: OSError escaped and turn 1 had "
                             "no row)")
            self.assertEqual(len(calls), 2,
                             "each turn is paid exactly once in this run")
            contained = rows[1]
            checks = contained["checks"]
            # Cross-lane contract (lane R2's audit floor; quoted verbatim):
            # a contained receipt row is one whose `checks` dict CONTAINS
            # the key `grade_contained` (value False) alongside
            # `completed: False` and `turn_trace_available` (bool); it may
            # lack every scenario-specific grader key. The audit floors such
            # rows to {completed, turn_trace_available} and skips scenario
            # recompute.
            self.assertIs(checks.get("grade_contained"), False)
            self.assertIs(checks.get("completed"), False)
            self.assertIs(checks.get("turn_trace_available"), False)
            self.assertNotIn("file_correct", checks,
                             "the contained row must not fabricate scenario "
                             "verdicts")
            self.assertNotIn("presented", checks)
            self.assertIs(contained["passed"], False)
            self.assertTrue(
                (args.output / self.ARTIFACT_TRIAL / "response-1.json").exists(),
                "the paid turn's response evidence must survive the "
                "containment (it was saved before the fault)")

    def test_resume_after_contained_row_skips_the_paid_turn(self):
        # The seal's prong 2: with the contained row in the receipt, resume
        # must skip the turn (zero model calls) instead of re-sending the
        # paid turn.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []
            args = self._faulted_artifact_run(root, calls)
            self.assertEqual(len(calls), 2)
            resume_calls = []

            def counting_resume(argv, **kwargs):
                resume_calls.append(argv)
                return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                       stderr="", returncode=0)

            with patch.object(sandbox_module, "bounded_run",
                              side_effect=counting_resume, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite_driver.run(args)
            self.assertEqual(resume_calls, [],
                             "resume must skip the contained turn (no "
                             "re-pay; RED pre-fix: the missing row re-sent "
                             "the paid turn)")
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual([row["turn"] for row in rows], [0, 1],
                             "the resume must not append duplicate rows")

    def test_honest_artifact_turns_keep_the_full_row_shape(self):
        # Honest control: without the fault the receipt shape is unchanged
        # (scenario grader keys present, no containment marker).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root, cases="artifact", repetitions=1)
            calls = []

            def counting_model(argv, **kwargs):
                calls.append(argv)
                return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                       stderr="", returncode=0)

            with patch.object(sandbox_module, "bounded_run",
                              side_effect=counting_model, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                suite_driver.run(args)
            self.assertEqual(len(calls), 2)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual([row["turn"] for row in rows], [0, 1])
            for row in rows:
                self.assertNotIn("grade_contained", row["checks"])
                self.assertIn("file_correct", row["checks"],
                              "the honest artifact row keeps its scenario "
                              "grader keys")

    def test_post_spend_runtime_error_propagates_without_contained_row(self):
        # L16 P3 invariant (eval-prompt-suite.py:1091-1092, :1103-1104):
        # RuntimeError is deliberately excluded from the post-spend
        # containment catch tuple so environment faults propagate with full
        # traceback instead of being disguised as contained receipt rows.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = suite_args(root, cases="artifact", repetitions=1)
            calls = []
            faulted = []

            def counting_model(argv, **kwargs):
                calls.append(argv)
                return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                       stderr="", returncode=0)

            real_checks_for = suite_driver.checks_for

            def faulting_checks_for(case, turn, *rest, **kwargs):
                if case == "artifact" and turn == 1:
                    faulted.append((case, turn))
                    raise RuntimeError("injected post-spend environment fault")
                return real_checks_for(case, turn, *rest, **kwargs)

            stderr_sink = io.StringIO()
            caught = None
            tb_text = ""
            with patch.object(sandbox_module, "bounded_run",
                              side_effect=counting_model, create=True), \
                    patch.object(suite_driver, "checks_for",
                                 side_effect=faulting_checks_for), \
                    contextlib.redirect_stdout(io.StringIO()), \
                    contextlib.redirect_stderr(stderr_sink):
                try:
                    suite_driver.run(args)
                except RuntimeError as error:
                    caught = error
                    tb_text = traceback.format_exc()

            self.assertIsNotNone(
                caught,
                "post-spend RuntimeError must propagate out of run(), not be "
                "contained into a receipt row")
            self.assertIn("injected post-spend environment fault", str(caught))
            self.assertIn("_run_locked", tb_text,
                          "propagated RuntimeError must preserve its traceback")
            self.assertIn("checks_for", tb_text)
            self.assertEqual(len(calls), 2,
                             "both turns must have reached spend before fault")
            self.assertEqual(faulted, [("artifact", 1)])
            self.assertTrue(
                (args.output / self.ARTIFACT_TRIAL / "response-1.json").exists(),
                "fault must fire inside the post-spend window after response save")
            self.assertEqual(stderr_sink.getvalue(), "",
                             "propagated RuntimeError must not emit containment warning")
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(
                [row["turn"] for row in rows], [0],
                "turn 1 RuntimeError must not be converted into a contained row")
            self.assertNotIn("grade_contained", rows[0]["checks"])


class CommunityPostSpendContainedRowPins(unittest.TestCase):
    """P2-3 (r13 seal, community half): the community driver's grade
    containment only spanned cases.grade; the stdout/stderr log writes, the
    response write and the artifacts-{turn}.json snapshot sat OUTSIDE it,
    so one OSError in that window escaped run() with NO receipt row and
    resume re-sent the paid turn. The containment try now spans the whole
    post-spend window (grade + artifact snapshot + response + logs) with
    the SAME contained-row shape, and the receipt append itself stays
    outside it.

    Cross-lane contract (lane R2's audit floor; quoted verbatim): a
    contained receipt row is one whose `checks` dict CONTAINS the key
    `grade_contained` (value False) alongside `completed: False` and
    `turn_trace_available` (bool); it may lack every scenario-specific
    grader key. The audit floors such rows to {completed,
    turn_trace_available} and skips scenario recompute."""

    def _faulted_community_run(self, root, calls):
        args = community_args(root, cases="consult", repetitions=1)

        def counting_model(argv, **kwargs):
            calls.append(argv)
            return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                   stderr="", returncode=0)

        real_write = community_driver.legacy.write

        def faulting_write(path, text):
            if Path(path).name == "artifacts-0.json":
                raise OSError("injected artifacts-0.json write fault")
            return real_write(path, text)

        with community_runtime(community_driver) as _proxy, \
                patch.object(community_driver.sandbox, "command",
                             return_value=[str(root / "synthetic-binary")]), \
                patch.object(sandbox_module, "bounded_run",
                             side_effect=counting_model, create=True), \
                patch.object(community_driver.legacy, "write", faulting_write), \
                contextlib.redirect_stderr(io.StringIO()):
            community_driver.run(args)
        return args

    def test_artifacts_write_fault_lands_contained_row_without_repay(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []
            args = self._faulted_community_run(root, calls)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 2,
                             "both paired trials must land receipt rows "
                             "(RED pre-fix: OSError escaped and no row was "
                             "appended)")
            self.assertEqual({row["variant"] for row in rows},
                             {"baseline", "candidate"})
            self.assertEqual(len(calls), 2,
                             "each trial is paid exactly once in this run")
            for row in rows:
                checks = row["checks"]
                # Cross-lane contract (lane R2's audit floor; quoted
                # verbatim): a contained receipt row is one whose `checks`
                # dict CONTAINS the key `grade_contained` (value False)
                # alongside `completed: False` and `turn_trace_available`
                # (bool); it may lack every scenario-specific grader key.
                # The audit floors such rows to {completed,
                # turn_trace_available} and skips scenario recompute.
                self.assertIs(checks.get("grade_contained"), False)
                self.assertIs(checks.get("completed"), False)
                self.assertIs(checks.get("turn_trace_available"), False)
                self.assertNotIn("no_tools", checks,
                                 "the contained row must not fabricate "
                                 "scenario verdicts")
                self.assertIs(row["passed"], False)
            for trial in (args.output / "trials").iterdir():
                self.assertTrue((trial / "response-0.json").exists(),
                                "the paid turn's response evidence must "
                                "survive (saved before the fault)")

    def test_resume_after_contained_row_skips_the_paid_turn(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []
            args = self._faulted_community_run(root, calls)
            self.assertEqual(len(calls), 2)
            resume_calls = []

            def counting_resume(argv, **kwargs):
                resume_calls.append(argv)
                return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                       stderr="", returncode=0)

            with community_runtime(community_driver), \
                    patch.object(community_driver.sandbox, "command",
                                 return_value=[str(root / "synthetic-binary")]), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=counting_resume, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                community_driver.run(args)
            self.assertEqual(resume_calls, [],
                             "resume must skip the contained turns (no "
                             "second model call; RED pre-fix: the missing "
                             "rows re-sent both paid turns)")
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 2,
                             "the resume must not append duplicate rows")

    def test_honest_community_turn_keeps_the_full_row_shape(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = community_args(root, cases="consult", repetitions=1)
            calls = []

            def counting_model(argv, **kwargs):
                calls.append(argv)
                return SimpleNamespace(stdout=json.dumps(scripted_report()),
                                       stderr="", returncode=0)

            with community_runtime(community_driver), \
                    patch.object(community_driver.sandbox, "command",
                                 return_value=[str(root / "synthetic-binary")]), \
                    patch.object(sandbox_module, "bounded_run",
                                 side_effect=counting_model, create=True), \
                    contextlib.redirect_stdout(io.StringIO()):
                community_driver.run(args)
            self.assertEqual(len(calls), 2)
            rows = suite_driver.load_receipts(args.output / "results.jsonl")
            self.assertEqual(len(rows), 2)
            for row in rows:
                self.assertNotIn("grade_contained", row["checks"])
                self.assertIn("no_tools", row["checks"],
                              "the honest consult row keeps its scenario "
                              "grader keys")


if __name__ == "__main__":
    unittest.main()
