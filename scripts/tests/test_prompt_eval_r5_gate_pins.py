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


if __name__ == "__main__":
    unittest.main()
