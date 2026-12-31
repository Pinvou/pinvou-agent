"""Suite pins for the .gitleaks.toml allowlist shapes the round-3 fixes
introduced and the round-4 mutation pass proved unpinned: reverting the
lark-base path alternation (the closed latent red) or the private-key
group's line-target exemption left scripts/tests fully green — only the CI
scan itself would have caught either reversion. These pins read the
checked-in config and fail closed on those shapes."""

import re
import tempfile
import tomllib
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
CONFIG_PATH = REPO_ROOT / ".gitleaks.toml"


def load_groups(path: Path = CONFIG_PATH) -> list[dict]:
    with path.open("rb") as handle:
        config = tomllib.load(handle)
    return config["allowlists"]


class LarkBasePathAlternationTests(unittest.TestCase):
    NEW_DOC = (
        "pinvou3-app/src-tauri/resources/common/bundle/lark-skills/lark-base/"
        "references/lark-base-app-block-data-config.md"
    )
    LEGACY_DOC = (
        "pinvou3-app/src-tauri/resources/common/bundle/skills/lark-base/"
        "references/lark-base-app-block-data-config.md"
    )

    def test_allowlist_covers_both_doc_path_spellings_and_nothing_else(self):
        # The doc was created under bundle/skills/lark-base/ and moved by a
        # contentless R100 rename to bundle/lark-skills/lark-base/ (c75f2fb2f);
        # the old path-only allowlist kept main green only until any future
        # in-window edit touched the doc lines at the current path. The
        # alternation must cover both spellings — and stay tight against
        # sibling documents at the same tree position.
        group = next(
            g
            for g in load_groups()
            if "lark-base-app-block-data-config" in "".join(g.get("paths", []))
        )
        patterns = [re.compile(p) for p in group["paths"]]
        for candidate in (self.NEW_DOC, self.LEGACY_DOC):
            self.assertTrue(
                any(p.fullmatch(candidate) for p in patterns), candidate
            )
        sibling = self.NEW_DOC.replace(
            "lark-base-app-block-data-config.md", "lark-base-other-doc.md"
        )
        self.assertFalse(any(p.fullmatch(sibling) for p in patterns))


class PrivateKeyExemptionShapeTests(unittest.TestCase):
    def test_private_key_group_keeps_line_target_over_main_path_set(self):
        # r2 review M1: the private-key rule's secret is a multiline
        # BEGIN-marker blob that cannot be value-anchored, and secret-start
        # anchoring exempted every private-key finding in the scoped files
        # including raw pasted keys — so this group intentionally stays
        # line-target over main's exact path set. All three paths must
        # stay: text_decode.rs's CI-window history carries the same marker
        # table as lib.rs (a first fix dropped it and the CI scan went red).
        group = next(
            g for g in load_groups() if g.get("targetRules") == ["private-key"]
        )
        self.assertEqual("AND", group.get("condition"))
        self.assertEqual("line", group.get("regexTarget"))
        # Round-7 review m-3: the path set is pinned by EQUALITY, not
        # membership — assertIn stayed green while an added path (say the
        # whole Tauri tree) quietly exempted private-key findings there, and
        # the line matcher exempts any string-literal-shaped BEGIN line, so
        # path widening is a real vector.
        self.assertEqual(
            [
                r'''^pinvou3-app/src-tauri/src/features/files/file_ingest\.rs$''',
                r'''^pinvou3-app/src-tauri/src/features/files/text_decode\.rs$''',
                r'''^pinvou-knowledge/src/lib\.rs$''',
            ],
            group.get("paths"),
        )

    def test_private_key_regexes_cannot_silently_vanish_or_widen(self):
        # Round-5 review minor 4: these are shape-pins — deleting the
        # regexes line entirely converts the group to a paths-only
        # exemption (everything at the three paths becomes exempt,
        # including non-literal real keys) while the assertions above
        # stay green, because regexTarget is still present and vacuous
        # without regexes. Pin the exact line-target pattern so both
        # deletion and widening are red.
        group = next(
            g for g in load_groups() if g.get("targetRules") == ["private-key"]
        )
        self.assertEqual(
            [
                "b?\"-----BEGIN (?:RSA |DSA |EC |OPENSSH |ENCRYPTED |PGP )"
                "?PRIVATE KEY(?: BLOCK)?-----"
            ],
            group.get("regexes"),
        )

    def test_exactly_one_private_key_allowlist_group_is_defined(self):
        # Round-8 review minor: every pin above reaches the private-key
        # group through next(...) — first match wins — and both shared-group
        # passes skip targetRules == ["private-key"], so the review's
        # mutation (appending a second private-key allowlist group) left
        # all five pins green. Pin the multiplicity itself: the config
        # defines exactly one private-key group. The detection is proven
        # against a mutated temp copy because the checked-in config is the
        # file being protected.
        private_key_groups = [
            g for g in load_groups() if g.get("targetRules") == ["private-key"]
        ]
        self.assertEqual(1, len(private_key_groups))
        with tempfile.TemporaryDirectory() as directory:
            mutated = Path(directory) / "gitleaks-duplicated.toml"
            mutated.write_text(
                CONFIG_PATH.read_text(encoding="utf-8")
                + "\n[[allowlists]]\n"
                'description = "appended second private-key group '
                '(round-8 mutation)"\n'
                'targetRules = ["private-key"]\n',
                encoding="utf-8",
            )
            duplicated = [
                g
                for g in load_groups(mutated)
                if g.get("targetRules") == ["private-key"]
            ]
            self.assertEqual(
                2,
                len(duplicated),
                "the appended duplicate must be counted — this is exactly "
                "what turns the pin above red if a second private-key "
                "group is added to the checked-in config",
            )


class SharedGroupsAreValueAnchoredTests(unittest.TestCase):
    def test_every_non_private_key_group_is_and_and_secret_anchored(self):
        # The conversion class this PR shipped: a shared allowlist may only
        # exempt the exact registered value (AND + regexTarget=secret +
        # fully anchored regex), so a longer value that merely shares a
        # registered prefix stays reported — the unanchored line-target
        # prefixes on main swallowed extended values.
        for group in load_groups():
            if group.get("targetRules") == ["private-key"]:
                continue  # documented multiline-blob exception
            # Round-6 review m-7: get("regexes", []) vacuated this loop when
            # a shared group's regexes key was deleted — the AND/secret
            # assertions stayed green while the group silently became a
            # paths-only exemption. Require a non-empty anchor list.
            regexes = group.get("regexes")
            self.assertTrue(
                isinstance(regexes, list) and regexes,
                (group["description"], "shared group must carry value anchors"),
            )
            self.assertEqual("AND", group.get("condition"), group["description"])
            self.assertEqual(
                "secret", group.get("regexTarget"), group["description"]
            )
            for pattern in regexes:
                self.assertTrue(
                    pattern.startswith("^") and pattern.endswith("$"),
                    (group["description"], pattern),
                )
                # A fully-anchored registered value is a literal or a bounded
                # alternation; an unbounded wildcard (^x-.*$) would re-widen
                # the exemption to every value sharing the prefix. Round-7
                # review m-3: the old `\.[*+]` scan only caught `.*`/`.+` —
                # `^sk-x[a-z0-9]*$` (mutation M7) stayed green while re-widening
                # the anchor to every suffix-sharing value. Ban EVERY unbounded
                # or any-char shape: unescaped `*`, `+`, and bare `.` (any
                # char), plus any `{` quantifier at all (open-ended `{n,}`
                # outright, and even bounded `{n,m}` has no place in a
                # literal-value anchor — the legitimate flexibility is `|`
                # alternation of literals and bounded `?` groups, both still
                # allowed).
                self.assertNotRegex(
                    pattern,
                    r"(?<!\\)[*+.{]",
                    (group["description"], pattern, "unbounded wildcard anchor"),
                )

    def test_shared_group_anchor_sets_are_pinned_exactly(self):
        # Round-7 review m-3 (mutation M15): the non-empty check was the only
        # group-1 value pin, so dropping a single registered value stayed
        # green. Pin each shared group's exact anchor list — any value drop,
        # swap, or addition is a reviewed change and must land here too.
        expected = {
            "Pinned upstream connector documentation uses synthetic IDs and tokens": [
                r'''^(?:wo1g3x54FzVEJ5yE|rBGBr2r1HmwanAGW)$''',
                r'''^Pd6l2Z7V8ZWydl7M$''',
                r'''^YhljsPiGfUgnVAg9urvRFd-BvSqRLxxxx$''',
                r'''^A2f5boKjfazMzesI9zKbmugTc4T$''',
            ],
            "Credential persistence tests use explicit non-production test keys": [
                r'''^sk-(?:test|legacy|custom|once)-secret-1234567890$''',
            ],
            "CLI provider-slot tests use an explicit non-production test key": [
                r'''^sk-test-slots-1234567890$''',
            ],
            "CLI models keyring rotation tests use explicit non-production test keys": [
                r'''^sk-rotate-(?:first|second)-1234567890$''',
            ],
            "Browser wrapper tests and browser-feature test constants use sequential hex tokens": [
                r'''^(?:0123456789abcdef|fedcba9876543210)$''',
            ],
            "Redaction unit-test corpus uses deliberately realistic but synthetic credential shapes": [
                r'''^(?:rt_live_abc123def456ghi789|pat_abcdefgh1234|GOCSPX-abcdef1234567890)$''',
                r'''^(?:AIzaSyB3dEfGhIjKlMnOpQrStUvWxYz012345|1234-5678-abcd-ef01)$''',
                r'''^(?:1a2b3c4d5e6f7g8h9i0j|abc123def456ghijkl|1//0abcDEFghiJKL)$''',
                r'''^(?:dXNlcjpwYXNz|sk-abcdef1234567890|sk-proj-secret123XYZ|sk-abcdefghijklmnopqrstuvwxyz)$''',
                r'''^eyJhbGciOiJIUzI1NiJ9\.eyJzdWIiOiIxMjM0NTY3ODkwIn0\.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c$''',
            ],
            "localStorage key name, not a credential": [
                r'''^pinvou_conversation_ui_v2$''',
            ],
            "Code comment documenting the redaction regex with an example value": [
                r'''^abc123def456$''',
            ],
            "Marketplace reconcile fixtures carry env-var NAME placeholders, not credentials": [
                r'''^PINVOU3_MCP_SECRET_PATSNAP_KEY$''',
            ],
            "Credential redaction unit-test corpus uses deliberately synthetic Slack token shapes": [
                r'''^xox[ar]-shortexample$''',
            ],
            "Marketplace redaction unit-test corpus uses deliberately synthetic Google-key and JWT shapes": [
                r'''^AIzaSyA1234567890abcdefghijklmnopqrstuv$''',
                r'''^eyJhbGciOiJIUzI1NiJ9\.eyJzdWIiOiIxMjM0NTY3ODkwIn0\.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U$''',
            ],
            "Audited evaluation content digests, never arbitrary manifest values": [
                r'''^(?:32de7566388daa48cd7c10625c59c6bff98c12a95b9d44388a40cfbdf656b6cd|4ab992b92fa5ac8d2b4862571340651186860f8ce7bb02d2b3e2555db04b7a03|1821d16da48d4d847156cbe3a0fad28a41be4ed922f786403bf065166550d37c|70dbb8b69ae34adc421157c749c0ac4e2a03d1fffe1a36256a4dee5eb049678b)$''',
            ],
        }
        actual = {
            group["description"]: group.get("regexes")
            for group in load_groups()
            if group.get("targetRules") != ["private-key"]
        }
        self.assertEqual(expected, actual,
                         "the shared-group allowlist anchors changed; update "
                         "this census as part of the reviewed change")


class SharedGroupScopeCensusTests(unittest.TestCase):
    def test_shared_group_paths_and_target_rules_are_pinned_exactly(self):
        # Round-9 review (mutations M8/M9 survived): each shared group's
        # anchor list is equality-pinned above, but its PATHS and
        # targetRules were unpinned — widening a path (say the browser
        # group's features/browser/.*\.rs to the whole src-tauri tree) or
        # appending a targetRule (jwt, aws-access-token) kept every pin
        # green while widening what the group exempts. Pin both by
        # equality per description; the private-key group's path set is
        # already equality-pinned above.
        expected_paths = {
            "Pinned upstream connector documentation uses synthetic IDs and tokens": [
                r'''^pinvou3-app/src-tauri/resources/common/bundle/dingtalk-skills/dws/references/products/doc(?:/doc-info)?\.md$''',
                r'''^pinvou3-app/src-tauri/resources/common/bundle/(?:lark-skills|skills)/lark-im/references/lark-im-reactions\.md$''',
                r'''^pinvou3-app/src-tauri/resources/common/bundle/(?:lark-skills|skills)/lark-base/references/lark-base-app-block-data-config\.md$''',
            ],
            "Credential persistence tests use explicit non-production test keys": [
                r'''^pinvou3-app/src-tauri/src/(?:platform/)?prefs(?:/.+)?\.rs$''',
                r'''^pinvou3-app/src-tauri/src/app/commands/tests\.rs$''',
            ],
            "CLI provider-slot tests use an explicit non-production test key": [
                r'''^pinvou-cli/crates/cli/tests/code_contract\.rs$''',
            ],
            "CLI models keyring rotation tests use explicit non-production test keys": [
                r'''^pinvou-cli/crates/cli/tests/models_contract\.rs$''',
            ],
            "Browser wrapper tests and browser-feature test constants use sequential hex tokens": [
                r'''^pinvou3-app/src-tauri/src/features/browser/.*\.rs$''',
                r'''^pinvou3-app/tests/browser_wrapper_.*\.test\.mjs$''',
            ],
            "Redaction unit-test corpus uses deliberately realistic but synthetic credential shapes": [
                r'''^pinvou3-app/tests/chat_turn_error_isolation\.test\.mjs$''',
            ],
            "localStorage key name, not a credential": [
                r'''^pinvou3-app/src/features/chat/ChatView\.jsx$''',
                r'''^pinvou3-app/src/features/codex/CodexAcpView\.jsx$''',
            ],
            "Code comment documenting the redaction regex with an example value": [
                r'''^pinvou3-app/src/shared/model-service-errors\.js$''',
            ],
            "Marketplace reconcile fixtures carry env-var NAME placeholders, not credentials": [
                r'''^pinvou3-app/src-tauri/src/features/marketplace/mod\.rs$''',
            ],
            "Credential redaction unit-test corpus uses deliberately synthetic Slack token shapes": [
                r'''^pinvou3-app/src-tauri/src/platform/credential_store\.rs$''',
            ],
            "Marketplace redaction unit-test corpus uses deliberately synthetic Google-key and JWT shapes": [
                r'''^pinvou3-app/src-tauri/src/platform/credential_store\.rs$''',
                r'''^pinvou3-app/src-tauri/src/features/marketplace/connectors\.rs$''',
            ],
            "Audited evaluation content digests, never arbitrary manifest values": [
                r'''^docs/prompt-optimization-evaluation/(?:extension-manifest-v2\.4\.5-(?:ornith-local|glm-cloud)|manifest-community-(?:ornith-local|glm-cloud)|manifest-v2\.4\.5-(?:ornith-local|glm-cloud)|source-manifest-v2\.4\.5|supplemental-api-v2\.3-manifest)\.json$''',
            ],
        }
        expected_rules = {
            description: ["generic-api-key"]
            for description in expected_paths
        }
        expected_rules["Redaction unit-test corpus uses deliberately realistic but synthetic credential shapes"] = [
            "generic-api-key",
            "jwt",
        ]
        expected_rules["Credential redaction unit-test corpus uses deliberately synthetic Slack token shapes"] = [
            "slack-legacy-workspace-token",
        ]
        expected_rules["Marketplace redaction unit-test corpus uses deliberately synthetic Google-key and JWT shapes"] = [
            "gcp-api-key",
            "jwt",
        ]
        shared = [
            g for g in load_groups() if g.get("targetRules") != ["private-key"]
        ]
        actual_paths = {g["description"]: g.get("paths") for g in shared}
        actual_rules = {g["description"]: g.get("targetRules") for g in shared}
        self.assertEqual(
            expected_paths, actual_paths,
            "the shared-group allowlist paths changed; update this census "
            "as part of the reviewed change",
        )
        self.assertEqual(
            expected_rules, actual_rules,
            "the shared-group targetRules changed; update this census "
            "as part of the reviewed change",
        )


class DefaultRulesRemainEnabledTests(unittest.TestCase):
    def test_extend_use_default_stays_true(self):
        # Round-9 review: there are no custom [[rules]] — the scan is the
        # upstream default ruleset gated by [extend]. Flipping useDefault
        # to false neuters the whole scan while every allowlist pin above
        # stays green (the workflow gate only requires "commits scanned"),
        # so the single most destructive config edit must be pinned.
        with CONFIG_PATH.open("rb") as handle:
            config = tomllib.load(handle)
        self.assertTrue(config["extend"]["useDefault"],
                        "useDefault=false disables the entire upstream "
                        "ruleset and must never ship silently")


if __name__ == "__main__":
    unittest.main()
