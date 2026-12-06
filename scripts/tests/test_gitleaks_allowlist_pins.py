"""Suite pins for the .gitleaks.toml allowlist shapes the round-3 fixes
introduced and the round-4 mutation pass proved unpinned: reverting the
lark-base path alternation (the closed latent red) or the private-key
group's line-target exemption left scripts/tests fully green — only the CI
scan itself would have caught either reversion. These pins read the
checked-in config and fail closed on those shapes."""

import re
import tomllib
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
CONFIG_PATH = REPO_ROOT / ".gitleaks.toml"


def load_groups() -> list[dict]:
    with CONFIG_PATH.open("rb") as handle:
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
        paths = "".join(group.get("paths", []))
        for expected in (
            "features/files/file_ingest",
            "features/files/text_decode",
            "pinvou-knowledge/src/lib",
        ):
            self.assertIn(expected, paths)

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
                # the exemption to every value sharing the prefix.
                self.assertNotRegex(
                    pattern,
                    r"\.[*+]",
                    (group["description"], pattern, "unbounded wildcard anchor"),
                )


if __name__ == "__main__":
    unittest.main()
