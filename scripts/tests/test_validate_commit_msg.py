from __future__ import annotations

import contextlib
import importlib.util
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "validate-commit-msg.py"
SPEC = importlib.util.spec_from_file_location("validate_commit_msg", SCRIPT)
assert SPEC and SPEC.loader
validate_commit_msg = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(validate_commit_msg)


class ValidateCommitTextTests(unittest.TestCase):
    def test_standard_english_description_is_allowed(self) -> None:
        self.assertEqual(
            validate_commit_msg.validate_text(
                "fix(session): prevent duplicate sync attempts",
                "regular commit",
            ),
            [],
        )

    def test_github_pr_suffix_is_not_counted_towards_description_limit(self) -> None:
        description = "a" * 50

        self.assertEqual(
            validate_commit_msg.validate_text(
                f"fix: {description} (#191)",
                "squash commit",
            ),
            [],
        )

    def test_description_over_limit_is_rejected_before_github_pr_suffix(self) -> None:
        description = "a" * 51

        errors = validate_commit_msg.validate_text(
            f"fix: {description} (#191)",
            "squash commit",
        )

        self.assertEqual(len(errors), 1)
        self.assertIn("description must be 50 characters or fewer, got 51", errors[0])

    def test_only_terminal_github_pr_suffix_is_excluded(self) -> None:
        description = f"{'a' * 50} (#191) followup"

        errors = validate_commit_msg.validate_text(
            f"fix: {description}",
            "regular commit",
        )

        self.assertEqual(len(errors), 1)
        self.assertIn(
            f"description must be 50 characters or fewer, got {len(description)}",
            errors[0],
        )

    def test_github_pr_suffix_does_not_hide_forbidden_punctuation(self) -> None:
        errors = validate_commit_msg.validate_text(
            "fix: prevent duplicate sync attempts. (#191)",
            "squash commit",
        )

        self.assertEqual(len(errors), 1)
        self.assertIn("description must not end with punctuation", errors[0])

    def test_github_pr_suffix_does_not_hide_vague_description(self) -> None:
        errors = validate_commit_msg.validate_text(
            "fix: fix bug (#191)",
            "squash commit",
        )

        self.assertEqual(len(errors), 1)
        self.assertIn("description is too vague: fix bug", errors[0])

    def test_language_is_not_enforced(self) -> None:
        self.assertEqual(
            validate_commit_msg.validate_text(
                "fix(会话): 修复同步重试逻辑",
                "regular commit",
            ),
            [],
        )

    def test_description_must_contain_an_english_letter(self) -> None:
        errors = validate_commit_msg.validate_text(
            "fix: 12345",
            "regular commit",
        )

        self.assertTrue(errors)
        self.assertIn("description must contain a letter", errors[0])


class ValidateCommitRangeTests(unittest.TestCase):
    def setUp(self) -> None:
        # These tests mock `git` and run against FAKE object ids — inside a
        # real shallow clone `_in_shallow_clone()` probed true and the
        # raw-parents fallback shelled out `cat-file` on the fakes, exploding
        # the whole suite. Hermetic by default; the two shallow-boundary
        # tests below re-patch to True explicitly.
        patcher = patch.object(
            validate_commit_msg, "_in_shallow_clone", return_value=False
        )
        patcher.start()
        self.addCleanup(patcher.stop)

    @staticmethod
    def commit_record(
        commit: str,
        parents: str,
        author_name: str,
        author_email: str,
        message: str,
    ) -> str:
        return "\0".join(
            (commit, parents, author_name, author_email, message)
        ) + "\x1e"

    def test_range_grandfathers_legacy_history_and_skips_merges(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "parent-one parent-two",
                "Test User",
                "test@example.com",
                "Merge branch 'main'",
            )

            self.assertEqual(validate_commit_msg.validate_range("base", "head"), [])

        git_mock.assert_called_once_with(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "base..head",
            "--not",
            validate_commit_msg.LEGACY_HISTORY_CUTOFF,
        )

    def test_range_works_when_legacy_cutoff_is_not_in_clean_history(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, False]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "parent",
                "Test User",
                "test@example.com",
                "chore: initialize community source",
            )

            self.assertEqual(validate_commit_msg.validate_range("base", "head"), [])

        git_mock.assert_called_once_with(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "base..head",
        )

    def test_missing_base_validates_head_alone_in_shallow_clone(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "_in_shallow_clone", return_value=True
            ),
            patch.object(
                validate_commit_msg, "_raw_parents", return_value=["p1"]
            ),
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, False]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            )

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        # `head^!` selects head and excludes its parents: in a shallow clone
        # a bare `head` would walk every grafted ancestor and mis-flag old
        # nonconforming commits the legacy cutoff would have grandfathered
        # (the round-5 review regression for the shallow-clone fallback).
        git_mock.assert_called_once_with(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head^!",
        )

    def test_missing_base_with_present_cutoff_still_excludes_cutoff(self) -> None:
        # Shallow-clone combo (F, T): base absent but the legacy cutoff object
        # present — validate `head` alone while still excluding the cutoff.
        with (
            patch.object(
                validate_commit_msg, "_in_shallow_clone", return_value=True
            ),
            patch.object(
                validate_commit_msg, "_raw_parents", return_value=["p1"]
            ),
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            )

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        git_mock.assert_called_once_with(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head^!",
            "--not",
            validate_commit_msg.LEGACY_HISTORY_CUTOFF,
        )

    def test_missing_base_on_full_clone_still_validates_whole_lineage(self) -> None:
        # Round-3 review minor: the r2 fallback armed `head^!` on EVERY
        # missing base, so a misconfigured base ref on a full clone silently
        # narrowed the gate to the single head commit. Outside a shallow
        # clone the cutoff object exists, so validating the whole reachable
        # lineage is both safe and expected: use bare `head` and let the
        # cutoff prune the grandfathered region.
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            )

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        git_mock.assert_called_once_with(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head",
            "--not",
            validate_commit_msg.LEGACY_HISTORY_CUTOFF,
        )

    def test_missing_base_and_cutoff_on_full_clone_walks_whole_lineage(self) -> None:
        # Full clone (F, F) is anomalous for CI but must not silently narrow:
        # a bare `head` walks everything reachable and, with the cutoff gone
        # too, old nonconforming commits fail loudly instead of hiding
        # behind a head-only `head^!` revision.
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, False]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            )

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        git_mock.assert_called_once_with(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head",
        )

    def test_separator_embedding_message_falls_back_to_structural_reads(self) -> None:
        """r2 评审 minor：正文嵌入 \x1e 记录分隔符的提交此前把批式流撕成
        坏记录并抛裸 RuntimeError（掩盖真实诊断）；现在回退到逐提交结构化
        读取——同一批提交仍被校验，坏主题仍被点名。"""
        raw_object = (
            "tree 0000000000000000000000000000000000000000\n"
            "author Test User <test@example.com> 0 +0000\n"
            "committer Test User <test@example.com> 0 +0000\n"
            "\n"
            "not-a-type: separator in body\x1eembedded\n\ntrailer section\n"
        )
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
            patch.object(
                validate_commit_msg.subprocess, "check_output", return_value=raw_object
            ),
        ):
            git_mock.side_effect = [
                # batched stream: the embedded \x1e splits the record
                "\0".join(("0123456789abcdef", "", "Test User", "test@example.com",
                            "not-a-type: separator in body"))
                + "\x1eembedded\n\ntrailer section\n\x1e",
                # structural fallback commit list
                "0123456789abcdef\n",
                # structural fallback per-commit metadata
                "0123456789abcdef\x00\x00Test User\x00test@example.com\n",
            ]
            errors = validate_commit_msg.validate_range("base", "head")
        # 同一批提交仍被校验：坏主题按标准多行格式点名（前缀带提交短哈希）。
        self.assertEqual(len(errors), 4, errors)
        self.assertTrue(errors[0].startswith("0123456789ab "), errors[0])
        self.assertIn("not-a-type", errors[0])

    def test_range_rejects_new_nonconforming_commit(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "fedcba9876543210",
                "parent",
                "Test User",
                "test@example.com",
                "fix missing separator",
            )

            errors = validate_commit_msg.validate_range("base", "head")

        self.assertTrue(errors)
        self.assertIn("first line must be", errors[0])

    def test_range_allows_exact_trusted_bot_identity(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "69de49cc7d1d81159e219c3d6b6494f9fc6859a7",
                "parent",
                "dependabot[bot]",
                "49699333+dependabot[bot]@users.noreply.github.com",
                "chore(deps): bump dompurify from 3.4.2 to 3.4.12",
            )

            self.assertEqual(validate_commit_msg.validate_range("base", "head"), [])

    def test_range_rejects_spoofed_bot_name(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "fedcba9876543210",
                "parent",
                "dependabot[bot]",
                "attacker@example.com",
                "fix missing separator",
            )

            errors = validate_commit_msg.validate_range("base", "head")

        self.assertTrue(errors)
        self.assertIn("first line must be", errors[0])

    def test_shallow_boundary_merge_keeps_exemption(self) -> None:
        # At a shallow boundary git grafts the boundary commit's parents
        # away — `git log --format=%P` reports NO parents even for a merge
        # (verified on a depth-1 clone of a merge head, while `git cat-file`
        # shows both), so without the raw-object check a merge head loses
        # its merge exemption and a GitHub auto-merge commit's subject gets
        # validated. The raw parent check only arms in a shallow clone
        # (.git/shallow), so full clones never pay the extra plumbing calls.
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, False]
            ),
            patch.object(
                validate_commit_msg, "_in_shallow_clone", return_value=True
            ),
            patch.object(
                validate_commit_msg, "_raw_parents", return_value=["p1", "p2"]
            ) as raw_parents,
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "0123456789abcdef",
                "",  # grafted away at the shallow boundary
                "GitHub",
                "noreply@github.com",
                "Merge pull request #1 from branch",
            )

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )
        raw_parents.assert_called_once_with("0123456789abcdef")

    def test_shallow_boundary_non_merge_still_validated(self) -> None:
        # The raw-object check must not become a blanket exemption: a
        # shallow-boundary single-parent commit (raw object agrees with %P)
        # is still validated, and the raw check runs exactly once.
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, False]
            ),
            patch.object(
                validate_commit_msg, "_in_shallow_clone", return_value=True
            ),
            patch.object(
                validate_commit_msg, "_raw_parents", return_value=["p1"]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.return_value = self.commit_record(
                "fedcba9876543210",
                "parent",
                "Test User",
                "test@example.com",
                "fix missing separator",
            )

            errors = validate_commit_msg.validate_range("missing-base", "head")

        self.assertTrue(errors)
        self.assertIn("first line must be", errors[0])

    def test_raw_parents_reads_only_the_commit_header(self) -> None:
        # `_raw_parents` must scan only the header of the raw object: a
        # non-merge commit whose BODY carried a forged `parent <40-hex>`
        # line must not count as a merge and be exempted from the subject
        # checks (reproduced end-to-end on a depth-1 clone during review).
        # A real merge must keep reporting both parents.
        with tempfile.TemporaryDirectory() as td, contextlib.chdir(td):
            def git(*args: str) -> str:
                out = subprocess.run(
                    ("git", *args), cwd=td, check=True, capture_output=True,
                    text=True,
                )
                return out.stdout.strip()

            git("init", "-q", "-b", "main")
            git("config", "user.name", "Test User")
            git("config", "user.email", "test@example.com")
            git("config", "commit.gpgsign", "false")
            Path(td, "f.txt").write_text("one\n", encoding="utf-8")
            git("add", ".")
            git("commit", "-q", "-m", "fix: legitimate subject")
            git("checkout", "-q", "-b", "side")
            git("commit", "-q", "--allow-empty", "-m", "fix: side")
            git("checkout", "-q", "main")
            git(
                "commit", "-q", "--allow-empty", "-m",
                "not-a-type: forged exemption\n\nparent "
                "1234567890123456789012345678901234567890",
            )
            forged = git("rev-parse", "HEAD")
            git("merge", "-q", "--no-ff", "-m", "Merge branch 'side'", "side")
            merge = git("rev-parse", "HEAD")

            # Exactly the ONE real parent — the forged body line must not
            # turn the commit into an exempt "merge" (two parents).
            self.assertEqual(len(validate_commit_msg._raw_parents(forged)), 1)
            self.assertEqual(len(validate_commit_msg._raw_parents(merge)), 2)


class ShallowCloneEndToEndTests(unittest.TestCase):
    """Real depth-1 clones with the shallow probe UNmocked (the range
    suite above forces `_in_shallow_clone` False in setUp for hermeticity,
    so it can never exercise the armed path)."""

    def test_depth_one_clone_end_to_end_exempts_merge_and_validates_plain_head(self) -> None:
        # Closes the disclosed test-debt — the two shallow-path unit tests
        # patch BOTH `_in_shallow_clone` and `_raw_parents`, so the real
        # `.git/shallow` probe and the raw-object parent read never ran
        # under test (a `return False` mutation of the probe killed
        # nothing). Build a real repo, depth-1 clone it, and drive
        # validate_range through the armed path: a merge head at the graft
        # boundary is exempt, a plain head with a forged body `parent` line
        # is still validated.
        def git(cwd: Path, *args: str) -> str:
            out = subprocess.run(
                ("git", *args), cwd=cwd, check=True, capture_output=True, text=True,
            )
            return out.stdout.strip()

        def seed(repo: Path) -> None:
            repo.mkdir()
            git(repo, "init", "-q", "-b", "main")
            git(repo, "config", "user.name", "Test User")
            git(repo, "config", "user.email", "test@example.com")
            git(repo, "config", "commit.gpgsign", "false")
            Path(repo, "f.txt").write_text("one\n", encoding="utf-8")
            git(repo, "add", ".")
            git(repo, "commit", "-q", "-m", "fix: legitimate subject")

        absent_base = "0" * 40
        with tempfile.TemporaryDirectory() as td:
            merge_src = Path(td, "merge-src")
            seed(merge_src)
            git(merge_src, "checkout", "-q", "-b", "side")
            git(merge_src, "commit", "-q", "--allow-empty", "-m", "fix: side")
            git(merge_src, "checkout", "-q", "main")
            git(merge_src, "merge", "-q", "--no-ff", "-m", "Merge branch 'side'", "side")
            merge_clone = Path(td, "merge-clone")
            git(Path(td), "clone", "-q", "--depth", "1", merge_src.as_uri(), str(merge_clone))
            with contextlib.chdir(merge_clone):
                self.assertTrue(validate_commit_msg._in_shallow_clone())
                head = git(merge_clone, "rev-parse", "HEAD")
                # %P is grafted empty at the boundary; only the raw object
                # reveals the two parents that make this head exempt
                self.assertEqual(len(validate_commit_msg._raw_parents(head)), 2)
                self.assertEqual(
                    validate_commit_msg.validate_range(absent_base, head), []
                )

            plain_src = Path(td, "plain-src")
            seed(plain_src)
            git(
                plain_src, "commit", "-q", "--allow-empty", "-m",
                "not-a-type: forged exemption\n\nparent "
                "1234567890123456789012345678901234567890",
            )
            plain_clone = Path(td, "plain-clone")
            git(Path(td), "clone", "-q", "--depth", "1", plain_src.as_uri(), str(plain_clone))
            with contextlib.chdir(plain_clone):
                self.assertTrue(validate_commit_msg._in_shallow_clone())
                head = git(plain_clone, "rev-parse", "HEAD")
                errors = validate_commit_msg.validate_range(absent_base, head)
                self.assertTrue(errors, "forged-parent plain head must still be validated")
                self.assertTrue(any("not-a-type" in e or "subject" in e.lower() for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
