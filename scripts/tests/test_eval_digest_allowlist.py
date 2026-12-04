"""Opt-in integration control for the narrow evaluation-digest exemption.

Run with PINVOU_GITLEAKS_BINARY=/absolute/path/to/gitleaks.
No credentials or network services are used; values below are synthetic.
"""

import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

REPO = Path(__file__).resolve().parents[2]
BINARY = os.environ.get("PINVOU_GITLEAKS_BINARY")


@unittest.skipUnless(BINARY, "opt-in pinned Gitleaks binary")
class EvaluationDigestAllowlist(unittest.TestCase):
    def test_only_audited_digest_inside_exact_manifest_path_is_ignored(self):
        known = json.loads((REPO / "docs/prompt-optimization-evaluation/source-manifest-v2.4.5.json").read_text())["evaluation_sources"]["prompt_eval_extra_api.py"]
        synthetic = hashlib.sha256(b"synthetic-negative-control-not-a-real-credential").hexdigest()
        config = tomllib.loads((REPO / ".gitleaks.toml").read_text())
        allowlist = next(row for row in config["allowlists"]
                         if row["description"].startswith("Audited evaluation content digests"))
        pattern = re.compile(allowlist["paths"][0])
        paths = sorted(path.relative_to(REPO).as_posix() for path in
                       (REPO / "docs/prompt-optimization-evaluation").glob("*.json")
                       if pattern.fullmatch(path.relative_to(REPO).as_posix()))
        self.assertEqual(len(paths), 8, "all eight audited manifest paths must exist")
        for manifest_path in paths:
            with self.subTest(path=manifest_path):
                self.assert_path_controls(manifest_path, known, synthetic)

    def assert_path_controls(self, manifest_path, known, synthetic):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = root / manifest_path
            manifest.parent.mkdir(parents=True)
            manifest.write_text(json.dumps({"prompt_eval_extra_api.py": known,
                                             "unknown_api.py": synthetic}, indent=2))
            (root / "unrelated.json").write_text(json.dumps({"prompt_eval_extra_api.py": known}))
            for command in [
                ["git", "init", "-q"],
                ["git", "add", "."],
                ["git", "-c", "user.name=Control", "-c", "user.email=control@example.invalid",
                 "commit", "-qm", "test: synthetic secret-scan controls"],
            ]:
                subprocess.run(command, cwd=root, check=True, capture_output=True)
            report = root / "findings.json"
            result = subprocess.run([
                BINARY, "detect", "--source", str(root), "--config", str(REPO / ".gitleaks.toml"),
                "--redact", "--report-format", "json", "--report-path", str(report), "--log-opts=-1",
            ], capture_output=True, text=True)
            self.assertEqual(result.returncode, 1, result.stderr)
            findings = json.loads(report.read_text())
            self.assertEqual(len(findings), 2)
            self.assertEqual({row["RuleID"] for row in findings}, {"generic-api-key"})
            self.assertEqual({row["File"] for row in findings}, {
                manifest_path, "unrelated.json",
            })
            # The real audited value is allowed only at its exact manifest path;
            # the different value at that path and the same value elsewhere fail.
            self.assertEqual(next(row for row in findings if row["File"] != "unrelated.json")["StartLine"], 3)


class DigestTraceability(unittest.TestCase):
    """Allowlist traceability needs no gitleaks binary — it is pure stdlib —
    so it must run in every lane, not only the armed secret-scan leg
    (review r1: the traceability guard previously slept inside the opt-in
    class and silently skipped everywhere else)."""

    def test_every_registered_digest_traces_to_a_manifest_recorded_value(self):
        # 评审 P3 收口：原字节核对只 exercises 4 个登记 digest 中的 1 个。
        # 此处对全部登记 digest 逐个核对——每个都必须恰好等于某个被豁免
        # manifest 里登记的评估语料摘要值（哈希是内容指纹，非凭据）。
        config = tomllib.loads((REPO / ".gitleaks.toml").read_text())
        allowlist = next(row for row in config["allowlists"]
                         if row["description"].startswith("Audited evaluation content digests"))
        registered = sorted({match for regex in allowlist["regexes"]
                             for match in re.findall(r"[0-9a-f]{64}", regex)})
        self.assertEqual(len(registered), 4, "count pin: 4 audited digests")
        manifests = sorted((REPO / "docs/prompt-optimization-evaluation").glob("*.json"))
        recorded = set()

        def walk(node):
            if isinstance(node, dict):
                for child in node.values():
                    walk(child)
            elif isinstance(node, list):
                for child in node:
                    walk(child)
            elif isinstance(node, str):
                recorded.add(node)

        for manifest_path in manifests:
            walk(json.loads(manifest_path.read_text()))
        for digest in registered:
            with self.subTest(digest=digest[:12]):
                self.assertIn(digest, recorded,
                              "allowlist 登记的 digest 必须逐字节等于某个被豁免 manifest "
                              "登记的评估语料摘要；无主 digest 属于扫描面变化，必须显式更新")


if __name__ == "__main__":
    unittest.main()
