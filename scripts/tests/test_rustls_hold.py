"""Pin the rustls hold versions across the three workspace locks.

The 2026-12 dependency sweep (#973) held the app and CLI graphs on rustls
0.23.46: 0.23.48 deprecates ring's `default_provider` ("no support for
post-quantum algorithms"), and the CodeWhale `codewhale-release` path calls
that function under `-D warnings`, so bumping in place would fail the whole
workspace build until that submodule migrates. The knowledge workspace has
no such consumer and swept in-range to 0.23.48, which is why the three
locks deliberately disagree.

Unlike the webpki-roots exception, this hold has no guard script or deny
rule: a routine `cargo update` silently moves it. This suite makes the
documented skew a deliberate, reviewed act — moving any of the three
versions (or collapsing the skew) must update this test and the hold
comment in `pinvou3-app/src-tauri/Cargo.toml` in the same change, with the
requirer-chain evidence in the commit message.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Each lock must hold exactly one rustls copy at the documented version.
# The 2026-12-24 gitlink consumption (parent PR #1064) lifted the former
# app/CLI hold at 0.23.46: CodeWhale#208 migrated every provider-install
# site to aws_lc_rs, so the ring default_provider deprecation no longer
# fires and all three locks now sit at 0.23.48.
EXPECTED_RUSTLS_VERSIONS = {
    "pinvou3-app/src-tauri/Cargo.lock": "0.23.48",
    "pinvou-cli/Cargo.lock": "0.23.48",
    "pinvou-knowledge/Cargo.lock": "0.23.48",
}

MANIFEST = "pinvou3-app/src-tauri/Cargo.toml"


def lockfile_rustls_versions(relative):
    text = (ROOT / relative).read_text(encoding="utf-8")
    return re.findall(r'\nname = "rustls"\nversion = "([^"]+)"', text)


class RustlsHoldTests(unittest.TestCase):
    def test_hold_versions_match_the_documented_set(self):
        for relative, expected in EXPECTED_RUSTLS_VERSIONS.items():
            versions = lockfile_rustls_versions(relative)
            self.assertEqual(
                versions,
                [expected],
                f"{relative}: the rustls hold expects exactly one copy at "
                f"{expected}. A different set means the hold moved (or the "
                "ring default_provider constraint was resolved) without "
                "updating this test and the hold comment in "
                f"{MANIFEST} — do both deliberately, with the "
                "requirer-chain evidence in the commit message.",
            )

    def test_app_manifest_still_declares_the_hold_rationale(self):
        # The hold lives as a comment on the app manifest's rustls
        # requirement; deleting the comment orphans the pinned versions this
        # suite enforces, so the two must move together.
        manifest = (ROOT / MANIFEST).read_text(encoding="utf-8")
        self.assertIn("锁 hold 0.23.46", manifest)


if __name__ == "__main__":
    unittest.main()
