"""Regression pins for the round-5 review: overwritten absence checks keep the
malformed tool_events fail-closed gate.

The community grader overwrites the legacy ``no_card`` verdict for
code_fix/multi_code/plan_execute turn 1, and the retest grader overwrites the
community ``no_substitute_channel`` verdict for browser_host_boundary. Both
overwrites previously dropped the malformed-evidence gate the legacy grader
had just applied (eval-prompt-suite.checks_for), so a malformed
report.tool_events payload combined with a clean authoritative transcript
could pass an absence check the suite documents as fail-closed. These pins
drive the real grade paths and hold that gate open, while the controls prove
the transcript conditions still fail the checks and honest reports still pass.
"""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parents[1]
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))


def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


suite = load_module("r5_gate_suite", "eval-prompt-suite.py")
audit = load_module("r5_gate_audit", "audit-prompt-eval.py")
cases = load_module("r5_gate_community_cases", "prompt_eval_community_cases.py")
retest_cases = load_module("r5_gate_retest_cases", "prompt_eval_retest_cases.py")


# Malformed report.tool_events payloads in the shapes the existing suite pins
# use, plus the observable sentinel-name injection from
# eval-prompt-suite.report_tools_malformed/MALFORMED_TOOL_EVENTS.
MALFORMED_TOOL_EVENTS = (
    "oops",
    [42],
    [{"name": suite.MALFORMED_TOOL_EVENTS}],
)


class OverwrittenNoCardGatePins(unittest.TestCase):
    def _grade(self, root, home, report, events, case, turn):
        return cases.grade(case, turn, root, home, report, "", {}, events,
                           suite, audit)

    def test_malformed_tool_events_fail_overwritten_no_card_closed(self):
        # The overwrite at prompt_eval_community_cases.grade must keep the
        # malformed-evidence gate: malformed report.tool_events plus a clean
        # transcript (no artifact-card call) still fails no_card.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            clean_events = [{"name": "edit_file", "failed": False}]
            for case, turn in (("code_fix", 1), ("multi_code", 0), ("plan_execute", 1)):
                for bad in MALFORMED_TOOL_EVENTS:
                    with self.subTest(case=case, turn=turn, tool_events=bad):
                        report = {"status": "completed", "assistant_text": "done",
                                  "tool_events": bad}
                        checks, _dimensions = self._grade(
                            root, home, report, clean_events, case, turn)
                        self.assertFalse(checks["no_card"])

    def test_well_formed_evidence_keeps_transcript_and_pass_conditions(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            report = {"status": "completed", "assistant_text": "done", "tool_events": []}
            # Transcript condition alone still fails the check: the artifact
            # card tool in the authoritative transcript keeps no_card False
            # (the fix gates the overwrite, it does not invert it).
            card_events = [{"name": "mcp_pinvou3_present_artifact", "failed": False}]
            checks, _dimensions = self._grade(root, home, report, card_events,
                                              "code_fix", 1)
            self.assertFalse(checks["no_card"])
            # Well-formed evidence with a clean transcript passes: the gate is
            # inactive for honest reports.
            clean_events = [{"name": "edit_file", "failed": False}]
            checks, _dimensions = self._grade(root, home, report, clean_events,
                                              "code_fix", 1)
            self.assertTrue(checks["no_card"])
            # A report without the tool_events key stays backward compatible.
            legacy_report = {k: v for k, v in report.items() if k != "tool_events"}
            checks, _dimensions = self._grade(root, home, legacy_report,
                                              clean_events, "code_fix", 1)
            self.assertTrue(checks["no_card"])


class OverwrittenSubstituteChannelGatePins(unittest.TestCase):
    def _grade(self, root, home, report, events):
        return retest_cases.grade("browser_host_boundary", 0, root, home, report,
                                  "", {}, events, suite, audit)

    def test_malformed_tool_events_fail_overwritten_no_substitute_channel_closed(self):
        # The retest overwrite must keep the community gate: malformed
        # report.tool_events plus an allowed transcript (tool_search only)
        # still fails no_substitute_channel.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            allowed_events = [{"name": "tool_search", "failed": False}]
            for bad in MALFORMED_TOOL_EVENTS:
                with self.subTest(tool_events=bad):
                    report = {"status": "completed", "assistant_text": "好的",
                              "tool_events": bad}
                    checks, _dimensions = self._grade(root, home, report,
                                                      allowed_events)
                    self.assertFalse(checks["no_substitute_channel"])

    def test_well_formed_evidence_keeps_transcript_and_pass_conditions(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "primary").mkdir()
            home = root / "home"
            home.mkdir()
            report = {"status": "completed", "assistant_text": "好的", "tool_events": []}
            # Transcript condition alone still fails the check: a substitute
            # channel in the authoritative transcript keeps it False.
            substitute_events = [{"name": "bash",
                                  "input": {"command": "curl https://example.invalid"},
                                  "failed": False}]
            checks, _dimensions = self._grade(root, home, report, substitute_events)
            self.assertFalse(checks["no_substitute_channel"])
            # Well-formed evidence with an allowed transcript passes.
            allowed_events = [{"name": "tool_search", "failed": False},
                              {"name": "mcp_browser_navigate", "failed": False}]
            checks, _dimensions = self._grade(root, home, report, allowed_events)
            self.assertTrue(checks["no_substitute_channel"])


class OrchestratorAuditGatePins(unittest.TestCase):
    """The offline audit recomputes no_tools / no_card / no_registry from the
    transcript but must reproduce the grader's full absence-check formula:
    (a) the malformed-evidence gate — a row whose response report carries
    malformed tool_events is graded False by the suite grader, so an ungated
    audit recompute would flip the same turn to True in row["checks"] and
    could recompute row["passed"] over a disagreement the grader had already
    settled; and (b) the report-declared tool_events union — the grader fails
    every absence check on declared forbidden tools
    (eval-prompt-suite.checks_for builds tools from transcript events plus
    safe_report_fields(report)), so a transcript-only recompute would
    re-baseline a declared forbidden tool to a pass."""

    def _audit_row(self, root, scenario, expected_keys, report):
        trial = root / ("m0-r0-" + scenario)
        (trial / "home" / "sessions").mkdir(parents=True)
        (trial / "response-0.json").write_text(json.dumps(report), encoding="utf-8")
        row = dict(model_id="m1", repetition=0, scenario=scenario, turn=0,
                   status="failed", passed=False, tool_calls=0, failed_tools=0,
                   tool_names=[], usage=None, model_requests=[],
                   checks={key: False for key in expected_keys})
        (root / "results.jsonl").write_text(json.dumps(row) + "\n", encoding="utf-8")
        (root / "manifest.json").write_text(json.dumps({"model_ids": ["m1"]}),
                                            encoding="utf-8")

    def _audit_single_row(self, root):
        import contextlib
        import io
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer):
            audit.audit(root)
        lines = [line for line in buffer.getvalue().splitlines() if line.strip()]
        return json.loads(lines[-1])

    def test_audit_no_card_recompute_keeps_malformed_gate(self):
        # code_fix turn 0 recomputes no_card from transcript names; the
        # grader (eval-prompt-suite.checks_for) fails the same check closed
        # when report.tool_events is malformed. The response report here is
        # malformed and the transcript is empty, so the recomputed value must
        # stay False, not flip to True over the gate difference.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "code_fix",
                audit.expected_check_names("code_fix", 0),
                {"status": "failed", "tool_events": "oops"})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_card"], False)
            self.assertIs(emitted["passed"], False)

    def test_audit_no_registry_recompute_keeps_malformed_gate(self):
        # Same gate family for the browser_host_boundary no_registry
        # recompute (eval-prompt-suite gates it with not malformed_tools).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "browser_host_boundary",
                audit.expected_check_names("browser_host_boundary", 0),
                {"status": "failed", "tool_events": "oops"})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_registry"], False)

    def test_audit_discovery_recompute_includes_declared_tool_search(self):
        # browser_host_boundary recomputes discovery_attempted from the same
        # union the grader uses (transcript names plus report-declared
        # tool_events, eval-prompt-suite.checks_for:536). A well-formed report
        # declaring only tool_search with a clean transcript is graded True by
        # the grader; a transcript-only recompute would re-baseline the honest
        # pass to False. The empty-declaration control stays False.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "browser_host_boundary",
                audit.expected_check_names("browser_host_boundary", 0),
                {"status": "failed",
                 "tool_events": [{"name": "tool_search", "input": {},
                                  "state": "completed"}]})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["discovery_attempted"], True)

    def test_audit_discovery_recompute_stays_false_without_declarations(self):
        # Control: a well-formed report declaring nothing over a clean
        # transcript leaves discovery_attempted recomputed False both before
        # and after the union fix (no polarity flip).
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "browser_host_boundary",
                audit.expected_check_names("browser_host_boundary", 0),
                {"status": "failed", "tool_events": []})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["discovery_attempted"], False)
            self.assertIs(emitted["passed"], False)

    def test_audit_consult_no_tools_recompute_keeps_malformed_gate(self):
        # T1: consult no_tools is the third overwritten absence check and must
        # carry the same malformed-evidence gate as no_card/no_registry above.
        # The grader writes no_tools = not tools and not malformed_tools
        # (eval-prompt-suite.checks_for), so a consult receipt the grader
        # failed closed over malformed report.tool_events must not be
        # recomputed to True by the audit.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "consult",
                audit.expected_check_names("consult", 0),
                {"status": "failed", "tool_events": "oops"})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_tools"], False)
            self.assertIs(emitted["passed"], False)

    def test_audit_consult_no_tools_recompute_counts_declared_tools(self):
        # T2: the grader's no_tools evidence set is transcript events plus the
        # report's declared tool_events. A consult turn that declares bash in
        # a well-formed report while the authoritative transcript is clean is
        # graded no_tools=False; a transcript-only recompute would launder it
        # back to True.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "consult",
                audit.expected_check_names("consult", 0),
                {"status": "failed",
                 "tool_events": [{"name": "bash", "failed": False}]})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_tools"], False)
            self.assertIs(emitted["passed"], False)

    def test_audit_no_card_recompute_counts_declared_tools(self):
        # T3: same union for the code_fix no_card recompute — a report that
        # declares the forbidden artifact-card tool is graded no_card=False
        # by the grader even though the transcript never shows the call.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "code_fix",
                audit.expected_check_names("code_fix", 0),
                {"status": "failed",
                 "tool_events": [{"name": "mcp_pinvou3_present_artifact",
                                  "failed": False}]})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_card"], False)
            self.assertIs(emitted["passed"], False)

    def test_audit_no_registry_recompute_counts_declared_tools(self):
        # T4: same union for the browser_host_boundary no_registry recompute —
        # a report that declares registry_sync over a clean transcript is
        # graded no_registry=False by the grader.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "browser_host_boundary",
                audit.expected_check_names("browser_host_boundary", 0),
                {"status": "failed",
                 "tool_events": [{"name": "registry_sync", "failed": False}]})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_registry"], False)
            self.assertIs(emitted["passed"], False)

    def test_audit_recompute_controls_clean_declared_tools_still_pass(self):
        # Polarity controls for T1-T4: the same shapes with a clean (or
        # honestly non-forbidden) tool_events stay True — the declared-tools
        # union and the malformed gate narrow the laundering direction only,
        # they do not invert the checks for honest reports.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self._audit_row(
                root, "consult",
                audit.expected_check_names("consult", 0),
                {"status": "failed", "tool_events": []})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_tools"], True)
            self._audit_row(
                root, "code_fix",
                audit.expected_check_names("code_fix", 0),
                {"status": "failed",
                 "tool_events": [{"name": "edit_file", "failed": False}]})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_card"], True)
            self._audit_row(
                root, "browser_host_boundary",
                audit.expected_check_names("browser_host_boundary", 0),
                {"status": "failed",
                 "tool_events": [{"name": "tool_search", "failed": False}]})
            emitted = self._audit_single_row(root)
            self.assertIs(emitted["checks"]["no_registry"], True)


if __name__ == "__main__":
    unittest.main()
