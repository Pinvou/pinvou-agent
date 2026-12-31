"""Regression pins for the round-3 sandbox P3 batch (FD-H lane).

P3-18: recover_session_id previously iterated the model-writable sessions
directory with no count cap (adversarial N files x 32 MiB capped parse each,
every recovery pass). The cap below makes over-cap directories skip recovery
entirely — a documented skip, not a raise, because the only caller treats
None as "no session recovered" and still writes the receipt (recovery is a
best-effort fallback, and a raise after model spend would lose the turn's
receipt).
"""

import importlib.util
import json
from pathlib import Path
import shutil
import sys
import tempfile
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


community_driver = load_module("p3s_community_driver", "eval-prompt-community.py")


def _session(name, prompt):
    payload = {"messages": [{"role": "user", "content": [{"type": "text", "text": prompt}]}]}
    return name, json.dumps(payload)


class RecoverSessionIdCapTests(unittest.TestCase):
    def _sessions_dir(self, entries):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root, ignore_errors=True)
        home = root / "home"
        sessions = home / "sessions"
        sessions.mkdir(parents=True)
        for name, text in entries:
            (sessions / name).write_text(text, encoding="utf-8")
        return root, home

    def test_over_cap_sessions_directory_skips_recovery_before_any_read(self):
        # P3-18: an over-cap sessions directory must recover nothing (None)
        # WITHOUT reading any file, instead of scanning every *.json at the
        # 32 MiB cap (unbounded adversarial cost per recovery pass). The
        # unique-match answer a full scan would have produced is exactly what
        # the pre-fix behavior returned here, so the None is a behavioral
        # change, not a restatement.
        # Reference the real module constant directly: a silent 64 fallback
        # would keep the fixtures self-consistent if the constant were
        # renamed or moved, re-testing nothing. Fail loud instead.
        limit = community_driver.MAX_RECOVERY_SESSION_FILES
        entries = [_session(f"filler-{index:04d}.json", f"filler-{index}")
                   for index in range(limit + 1)]
        entries.append(_session("zz-real.json", "recover-me"))
        root, home = self._sessions_dir(entries)
        with patch.object(community_driver.sandbox, "trial_file_text") as reader:
            self.assertIsNone(community_driver.recover_session_id(root, home, "recover-me"))
            reader.assert_not_called()

    def test_directory_at_the_cap_keeps_unique_match_recovery(self):
        # Boundary control: exactly MAX_RECOVERY_SESSION_FILES entries with
        # one match still recovers (the cap skips only `>` the cap, so honest
        # directories at the boundary keep today's semantics).
        limit = community_driver.MAX_RECOVERY_SESSION_FILES
        entries = [_session(f"filler-{index:04d}.json", f"filler-{index}")
                   for index in range(limit - 1)]
        entries.append(_session("zz-real.json", "recover-me"))
        self.assertEqual(len(entries), limit)
        root, home = self._sessions_dir(entries)
        self.assertEqual(community_driver.recover_session_id(root, home, "recover-me"),
                         "zz-real")

    def test_below_cap_directory_keeps_multi_match_rejection(self):
        # Control: under the cap the uniqueness contract is unchanged — two
        # matching sessions still recover nothing.
        entries = [_session("a.json", "recover-me"), _session("b.json", "recover-me")]
        root, home = self._sessions_dir(entries)
        self.assertIsNone(community_driver.recover_session_id(root, home, "recover-me"))


if __name__ == "__main__":
    unittest.main()
