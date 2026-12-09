"""Strict maintenance identity and fixed-tag checks using an isolated real Git remote.

Only fixture constants point to a file transport. The shipped verifier retains
its exact HTTPS URL; no global URL rewrite or pre-existing object store is used.

Both harnesses drive the verifier over file:// transport, so TLS-pin regressions
that only break live HTTPS (the historical `-c http.sslCAInfo=` failure the live
verifier caught) stay green here; the wrapper's env-emptiness guards below are
the CI-visible stand-in (see clean_git in scripts/verify-public-submodule.sh).
"""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BASH = "C:/Program Files/Git/bin/bash.exe" if os.name == "nt" and Path("C:/Program Files/Git/bin/bash.exe").exists() else shutil.which("bash")
GIT = shutil.which("git")
URL = "https://github.com/Pinvou/CodeWhale.git"
BASELINE = "61cb769be5b33abc64f64da4272f5b39a8b6c1fd"


@unittest.skipUnless(BASH and GIT, "real Git and bash required")
class PublicStrictMaintenanceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.source = self.root / "source"
        self.source.mkdir()
        self.env = os.environ.copy()
        for key in list(self.env):
            if key.startswith("GIT_") or key in ("SSH_ASKPASS",):
                self.env.pop(key)
        self.env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        self.git(self.source, "init", "--quiet")
        self.git(self.source, "config", "user.name", "Controlled fixture")
        self.git(self.source, "config", "user.email", "fixture@example.invalid")
        self.base = self.commit("baseline")
        self.pin = self.commit("registered")
        self.advanced = self.commit("maintenance advanced")
        self.git(self.source, "branch", "pinvou3-clean", self.advanced)
        self.git(self.source, "tag", "pinvou-v0.9.12-r3", self.base)
        self.git(self.source, "checkout", "--quiet", "--detach", self.pin)
        self.candidate = self.commit("published candidate outside maintenance")
        self.git(self.source, "branch", "candidate", self.candidate)
        self.remote = self.root / "public.git"
        self.git(self.root, "clone", "--quiet", "--bare", str(self.source), str(self.remote))
        self.parent = self.root / "parent"
        (self.parent / "scripts").mkdir(parents=True)
        self.git(self.parent, "init", "--quiet")
        self.remote_url = self.remote.as_uri()
        (self.parent / ".gitmodules").write_text(
            '[submodule "CodeWhale"]\n path = CodeWhale\n url = ' + self.remote_url + '\n', encoding="utf-8")
        self.scratch = self.root / "scratch"
        self.scratch.mkdir()
        self.env["TMPDIR"] = self.scratch.as_posix()
        self.configure(self.advanced)

    def git(self, cwd, *args):
        result = subprocess.run([GIT, "-C", str(cwd), *args], env=self.env,
                                text=True, encoding="utf-8", capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def commit(self, message):
        self.git(self.source, "commit", "--quiet", "--allow-empty", "-m", message)
        return self.git(self.source, "rev-parse", "HEAD")

    def configure(self, pin, closed=False):
        self.git(self.parent, "update-index", "--add", "--cacheinfo", "160000", pin, "CodeWhale")
        script = (ROOT / "scripts/verify-public-submodule.sh").read_text(encoding="utf-8")
        script = script.replace(URL, self.remote_url)
        script = script.replace(f'TRANSITION_BASELINE="{BASELINE}"',
                                f'TRANSITION_BASELINE="{self.base if not closed else ""}"')
        (self.parent / "scripts/verify-public-submodule.sh").write_text(script, encoding="utf-8")

    def run_verifier(self, *arguments, ambient=None):
        env = self.env.copy()
        env.update(ambient or {})
        verifier = (self.parent / "scripts/verify-public-submodule.sh").as_posix()
        command = [BASH, verifier, *arguments]
        if "PINVOU_WRAPPER_BIN" in env:
            env["PINVOU_VERIFIER"] = verifier
            command = [BASH, "-c", 'if command -v cygpath >/dev/null; then p="$(cygpath -u "$PINVOU_WRAPPER_BIN")"; else p="$PINVOU_WRAPPER_BIN"; fi; export PATH="$p:$PATH"; exec bash "$PINVOU_VERIFIER" "$@"', "verifier", *arguments]
        result = subprocess.run(command,
                                cwd=self.parent, env=env, text=True, encoding="utf-8",
                                errors="replace", capture_output=True, timeout=60)
        self.assertEqual(list(self.scratch.iterdir()), [], "temporary bare repository is cleaned on success and failure")
        return result

    def test_default_requires_exact_maintenance_head(self):
        result = self.run_verifier()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("基线过渡期校验通过", result.stdout)
        self.configure(self.pin)
        rejected = self.run_verifier()
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn(self.advanced, rejected.stderr)
        self.assertIn(self.pin, rejected.stderr)

    def test_registered_snapshot_argument_is_unsupported_before_remote_io(self):
        # Invalid configuration must not hide removed-mode argument refusal.
        (self.parent / ".gitmodules").write_text("invalid fixture config\n", encoding="utf-8")
        result = self.run_verifier("--registered-snapshot")
        self.assertEqual(result.returncode, 2)
        self.assertIn("unknown argument", result.stderr)

    def test_remote_children_cannot_inherit_tls_disable_or_askpass(self):
        wrapper = self.root / "transport-bin"
        wrapper.mkdir()
        script = wrapper / "git"
        script.write_text(
            '#!/usr/bin/env bash\nset -euo pipefail\n'
            'for arg in "$@"; do\n'
            ' if [[ "$arg" == ls-remote || "$arg" == fetch ]]; then\n'
            '  [[ -z "${GIT_SSL_NO_VERIFY:-}" && -z "${GIT_ASKPASS:-}" && -z "${SSH_ASKPASS:-}" ]] || exit 128\n'
            ' fi\ndone\nexec "$PINVOU_REAL_GIT" "$@"\n', encoding="utf-8")
        script.chmod(0o755)
        result = self.run_verifier( ambient={
            "PINVOU_WRAPPER_BIN": wrapper.as_posix(), "PINVOU_REAL_GIT": Path(GIT).as_posix(),
            "GIT_SSL_NO_VERIFY": "1", "GIT_ASKPASS": "invalid-helper", "SSH_ASKPASS": "invalid-helper",
        })
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_public_candidate_cannot_override_exact_maintenance_identity(self):
        self.configure(self.candidate)
        self.assertNotEqual(self.run_verifier().returncode, 0)

    def test_strict_maintenance_identity_refuses_advanced_tag(self):
        # 校验器只认 gitlink 与维护 tag 的严格一致；fork-guard 登记是另一道
        # 门、从不被本脚本读取（已退役的 registered-snapshot 许可在这里留下
        # 过一个从不生效的 fork-guard 写入，已删）。
        self.configure(self.pin)
        self.assertNotEqual(self.run_verifier().returncode, 0)

    def test_noncommit_index_pin_is_rejected_by_strict_identity(self):
        tree = self.git(self.source, "rev-parse", f"{self.pin}^{{tree}}")
        self.configure(tree)
        self.assertNotEqual(self.run_verifier().returncode, 0)

    def test_moved_tag_is_rejected(self):
        self.git(self.remote, "update-ref", "refs/tags/pinvou-v0.9.12-r3", self.pin)
        self.assertNotEqual(self.run_verifier().returncode, 0)

    def test_annotated_tag_peels_to_fixed_commit(self):
        self.git(self.source, "tag", "-f", "-a", "pinvou-v0.9.12-r3", self.base, "-m", "fixed baseline")
        self.git(self.source, "push", "--quiet", "--force", str(self.remote), "refs/tags/pinvou-v0.9.12-r3")
        result = self.run_verifier()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_unrelated_public_index_pin_is_rejected_by_maintenance_identity(self):
        self.git(self.source, "checkout", "--quiet", "--orphan", "unrelated")
        unrelated = self.commit("unrelated root")
        self.git(self.source, "push", "--quiet", str(self.remote), "HEAD:refs/heads/unrelated")
        # Keep maintenance at the real advanced commit; strict identity rejects
        # this unrelated public object before any old ancestry allowance.
        self.configure(unrelated)
        self.assertNotEqual(self.run_verifier().returncode, 0)

    def test_local_rewrites_and_ambient_poison_channels_cannot_bypass_remote_refs(self):
        # Round-8 review minor: one aggregate exit code after poisoning every
        # channel at once can mask which clean_git strip regressed. Poison
        # exactly one channel per subTest so the failing channel is named, and
        # guard the fresh-repo child env with the wrapper: a leaked variable
        # fails ls-remote, which is the only CI-visible detector for the TLS
        # channels over file:// transport.
        channels = {
            "GIT_DIR+GIT_INDEX_FILE": {
                "GIT_DIR": "/absent-controlled-repository",
                "GIT_INDEX_FILE": "/absent-controlled-index",
            },
            "GIT_OBJECT_DIRECTORY+GIT_ALTERNATE_OBJECT_DIRECTORIES": {
                "GIT_OBJECT_DIRECTORY": "/absent-controlled-object-store",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES": "/absent-controlled-alternate",
            },
            "GIT_CONFIG_PARAMETERS+GIT_CONFIG_COUNT/KEY/VALUE-insteadOf": {
                "GIT_CONFIG_PARAMETERS": "invalid injected config", "GIT_CONFIG_COUNT": "1",
                "GIT_CONFIG_KEY_0": "url.file:///absent-controlled-fixture/.insteadOf",
                "GIT_CONFIG_VALUE_0": self.remote_url,
            },
            "GIT_SSL_NO_VERIFY": {"GIT_SSL_NO_VERIFY": "1"},
            "GIT_SSL_VERSION": {"GIT_SSL_VERSION": "tlsv1.0"},
            "SSL_CERT_FILE/DIR+GIT_SSL_CAINFO/CAPATH": {
                "SSL_CERT_FILE": "/absent-controlled-ca.crt", "SSL_CERT_DIR": "/absent-controlled-certs",
                "GIT_SSL_CAINFO": "/absent-controlled-ca.crt", "GIT_SSL_CAPATH": "/absent-controlled-certs",
            },
            "GIT_ASKPASS+SSH_ASKPASS": {
                "GIT_ASKPASS": "invalid-credential-helper", "SSH_ASKPASS": "invalid-credential-helper",
            },
        }
        # clean_git neutralizes these with env -u; GIT_CONFIG_COUNT/KEY/VALUE
        # rely on GIT_CONFIG_COUNT=0 instead, so only COUNT gets an equality
        # guard (KEY_0/VALUE_0 legitimately survive with COUNT=0).
        stripped = sorted({name for ambient in channels.values() for name in ambient
                           if name not in ("GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0")})
        wrapper = self.root / "transport-bin"
        wrapper.mkdir(exist_ok=True)
        script = wrapper / "git"
        script.write_text(
            '#!/usr/bin/env bash\nset -euo pipefail\n'
            'for arg in "$@"; do\n'
            ' if [[ "$arg" == ls-remote || "$arg" == fetch ]]; then\n'
            + "".join(f'  [[ -z "${{{name}:-}}" ]] || exit 128\n' for name in stripped)
            + '  [[ "${GIT_CONFIG_COUNT:-0}" == 0 ]] || exit 128\n'
            ' fi\ndone\nexec "$PINVOU_REAL_GIT" "$@"\n', encoding="utf-8")
        script.chmod(0o755)
        transport = {"PINVOU_WRAPPER_BIN": wrapper.as_posix(),
                     "PINVOU_REAL_GIT": Path(GIT).as_posix()}
        # A caller-local rewrite would make the valid remote disappear if it
        # leaked into ls-remote. The remote query must use the fresh bare repo.
        rewrite_key = "url.file:///absent-controlled-fixture/.insteadOf"
        self.git(self.parent, "config", rewrite_key, self.remote_url)
        self.addCleanup(self.git, self.parent, "config", "--unset", rewrite_key)
        for channel, ambient in channels.items():
            with self.subTest(channel=channel):
                result = self.run_verifier(ambient={**transport, **ambient})
                self.assertEqual(result.returncode, 0, f"{channel}: {result.stderr}")
        with self.subTest(channel="parent-config-url.insteadOf-rewrite"):
            result = self.run_verifier(ambient=transport)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_missing_remote_cannot_use_local_objects(self):
        self.git(self.remote, "update-ref", "-d", "refs/heads/pinvou3-clean")
        self.assertNotEqual(self.run_verifier().returncode, 0)

    def test_unavailable_remote_fails_closed_and_cleans_scratch(self):
        self.remote_url = (self.root / "absent-public.git").as_uri()
        (self.parent / ".gitmodules").write_text(
            '[submodule "CodeWhale"]\n path = CodeWhale\n url = ' + self.remote_url + '\n', encoding="utf-8")
        self.configure(self.advanced)
        result = self.run_verifier()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("公开 CodeWhale refs", result.stderr)

    def test_closed_window_keeps_three_way_equality(self):
        self.configure(self.pin, closed=True)
        self.git(self.remote, "update-ref", "refs/tags/pinvou-v0.9.12-r3", self.pin)
        self.assertNotEqual(self.run_verifier().returncode, 0)
        self.git(self.remote, "update-ref", "refs/heads/pinvou3-clean", self.pin)
        result = self.run_verifier()
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
