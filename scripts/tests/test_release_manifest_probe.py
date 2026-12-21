import subprocess
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
RELEASE_SCRIPTS = (
    REPO_ROOT / "scripts" / "release-deb.sh",
    REPO_ROOT / "scripts" / "release-macos.sh",
)


class CommunityReleaseContractTests(unittest.TestCase):
    def test_release_scripts_are_valid_bash(self):
        for script in RELEASE_SCRIPTS:
            with self.subTest(script=script.name):
                subprocess.run(["bash", "-n", str(script)], check=True)

    def test_release_scripts_only_publish_to_github(self):
        for script in RELEASE_SCRIPTS:
            source = script.read_text(encoding="utf-8")
            with self.subTest(script=script.name):
                self.assertIn('gh release view "$TAG"', source)
                self.assertIn('gh release upload "$TAG"', source)
                self.assertIn("-community", source)
                self.assertNotIn("ssh ", source)
                self.assertNotIn("rsync ", source)
                self.assertNotIn("pinvou.com", source)

    def test_release_scripts_emit_the_unified_community_asset_names(self):
        # The `-community` assert above is equally satisfied by the pre-#931
        # underscore form (`..._${VERSION}_linux-...`), so the separator
        # alignment had no pin and a silent revert would pass CI (the script
        # builds ASSET itself and `gh release upload` succeeds with any name).
        # Pin the literal asset filenames instead; the ${ARCH} segment comes
        # from the bundler's dpkg name, pinned by
        # test_deb_script_reads_the_architecture_off_the_built_artifact.
        expected = {
            "release-deb.sh": "pinvou-agent_${VERSION}-linux-${ARCH}-community.deb",
            "release-macos.sh": "pinvou-agent_${VERSION}-macos-universal-community.dmg",
        }
        retired = {
            "release-deb.sh": "_linux-",
            "release-macos.sh": "_macos-universal",
        }
        for script in RELEASE_SCRIPTS:
            source = script.read_text(encoding="utf-8")
            with self.subTest(script=script.name):
                self.assertIn(expected[script.name], source)
                self.assertNotIn(retired[script.name], source)

    def test_release_scripts_take_the_version_from_the_VERSION_authority(self):
        """Cross-comparing the packaging files passes when all of them are stale."""
        for script in RELEASE_SCRIPTS:
            source = script.read_text(encoding="utf-8")
            with self.subTest(script=script.name):
                self.assertIn('scripts/sync-version.mjs" --check', source)
                self.assertIn('< "$REPO_ROOT/VERSION"', source)
                self.assertNotIn("V_TAURI", source)
                self.assertNotIn("Version mismatch", source)

    def test_deb_script_reads_the_architecture_off_the_built_artifact(self):
        """dpkg's `|| echo amd64` default guessed, then failed on a name never built."""
        source = (REPO_ROOT / "scripts" / "release-deb.sh").read_text(encoding="utf-8")
        self.assertNotIn("dpkg --print-architecture", source)
        self.assertIn('BUILT=("$DEB_DIR/pinvou3_${VERSION}_"*.deb)', source)
        self.assertIn('[ "${#BUILT[@]}" -ne 1 ]', source)


if __name__ == "__main__":
    unittest.main()
