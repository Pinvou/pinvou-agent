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

    def test_line_separator_bytes_do_not_truncate_the_subject(self) -> None:
        # Round-6 review m-9: str.splitlines() also breaks at U+001C/001D/001E,
        # U+0085, and U+2028/2029, so a subject embedding one of those bytes
        # passed the 50-char gate on its short prefix while git sees one long
        # line. The gate must measure the real first line.
        for separator in ("\x1c", "\x1d", "\x1e", "\x85", "\u2028", "\u2029"):
            with self.subTest(separator=separator.encode("unicode_escape")):
                subject = f"fix: {'a' * 40}{separator}{'b' * 40}"
                errors = validate_commit_msg.validate_text(subject, "probe")
                self.assertTrue(
                    any("50 characters or fewer" in error for error in errors),
                    (separator, errors),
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


class ValidateFileTests(unittest.TestCase):
    def test_raw_byte_message_file_is_named_as_error(self) -> None:
        """Round-8 review minor: the raw-byte path in validate_file (a
        MERGE_MSG produced from a raw-byte commit is producible via a merge)
        had no coverage — a regression back to a bare UnicodeDecodeError
        traceback on the hook path would have slipped silently. A message
        file with an invalid UTF-8 byte must fail as a NAMED validation
        error carrying the file path, not crash."""
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "COMMIT_EDITMSG")
            path.write_bytes(b"feat: raw byte \xff subject\n")

            errors = validate_commit_msg.validate_file(path)

        self.assertEqual(len(errors), 1, errors)
        self.assertIn(str(path), errors[0])
        self.assertIn("unreadable commit message file", errors[0])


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

    @staticmethod
    def cat_file_batch_stream(objects: list[tuple[str, str]]) -> bytes:
        """Size-exact `git cat-file --batch` response framing: `<oid> commit
        <size>\\n<body>\\n` per object, mirroring what the structural
        fallback consumes."""
        stream = bytearray()
        for oid, raw in objects:
            body = raw.encode("utf-8")
            stream += f"{oid} commit {len(body)}\n".encode("ascii") + body + b"\n"
        return bytes(stream)

    def test_range_grandfathers_legacy_history_and_skips_merges(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "parent-one parent-two",
                "Test User",
                "test@example.com",
                "Merge branch 'main'",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(validate_commit_msg.validate_range("base", "head"), [])

        # Round-9 review: the batched log call is joined by one message-free
        # id-list probe used to judge the record leads — two log calls total.
        git_mock.assert_any_call(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "base..head",
            "--not",
            validate_commit_msg.LEGACY_HISTORY_CUTOFF,
        )
        self.assertEqual(git_mock.call_count, 2)

    def test_range_works_when_legacy_cutoff_is_not_in_clean_history(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, False]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "parent",
                "Test User",
                "test@example.com",
                "chore: initialize community source",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(validate_commit_msg.validate_range("base", "head"), [])

        # Round-9 review: the batched log call is joined by one message-free
        # id-list probe used to judge the record leads — two log calls total.
        git_mock.assert_any_call(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "base..head",
        )
        self.assertEqual(git_mock.call_count, 2)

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        # `head^!` selects head and excludes its parents: in a shallow clone
        # a bare `head` would walk every grafted ancestor and mis-flag old
        # nonconforming commits the legacy cutoff would have grandfathered
        # (the round-5 review regression for the shallow-clone fallback).
        # Round-9 review: the batched log call is joined by one message-free
        # id-list probe used to judge the record leads — two log calls total.
        git_mock.assert_any_call(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head^!",
        )
        self.assertEqual(git_mock.call_count, 2)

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        # Round-9 review: the batched log call is joined by one message-free
        # id-list probe used to judge the record leads — two log calls total.
        git_mock.assert_any_call(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head^!",
            "--not",
            validate_commit_msg.LEGACY_HISTORY_CUTOFF,
        )
        self.assertEqual(git_mock.call_count, 2)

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        # Round-9 review: the batched log call is joined by one message-free
        # id-list probe used to judge the record leads — two log calls total.
        git_mock.assert_any_call(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head",
            "--not",
            validate_commit_msg.LEGACY_HISTORY_CUTOFF,
        )
        self.assertEqual(git_mock.call_count, 2)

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "parent",
                "Test User",
                "test@example.com",
                "fix: keep the community gate hermetic",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )

        # Round-9 review: the batched log call is joined by one message-free
        # id-list probe used to judge the record leads — two log calls total.
        git_mock.assert_any_call(
            "log",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
            "head",
        )
        self.assertEqual(git_mock.call_count, 2)

    def test_separator_embedding_message_falls_back_to_structural_reads(self) -> None:
        """r2 评审 minor：正文嵌入 \x1e 记录分隔符的提交此前把批式流撕成
        坏记录并抛裸 RuntimeError（掩盖真实诊断）；现在回退到单趟
        cat-file --batch 的定长结构化读取——同一批提交仍被校验，坏主题仍
        被点名。"""
        raw_object = (
            "tree 0000000000000000000000000000000000000000\n"
            "author Test User <test@example.com> 0 +0000\n"
            "committer Test User <test@example.com> 0 +0000\n"
            "\n"
            "not-a-type: separator in body\x1eembedded\n\ntrailer section\n"
        )
        batch = self.cat_file_batch_stream([("0123456789abcdef0123456789abcdef01234567", raw_object)])
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
            patch.object(
                validate_commit_msg.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    args=("git", "cat-file", "--batch"), returncode=0, stdout=batch
                ),
            ),
        ):
            git_mock.side_effect = [
                # batched stream: the embedded \x1e splits the record
                "\0".join(("0123456789abcdef0123456789abcdef01234567", "", "Test User", "test@example.com",
                            "not-a-type: separator in body"))
                + "\x1eembedded\n\ntrailer section\n\x1e",
                # structural fallback commit list
                "0123456789abcdef0123456789abcdef01234567\n",
            ]
            errors = validate_commit_msg.validate_range("base", "head")
        # 同一批提交仍被校验：坏主题按标准多行格式点名（前缀带提交短哈希）。
        self.assertEqual(len(errors), 4, errors)
        self.assertTrue(errors[0].startswith("0123456789ab "), errors[0])
        self.assertIn("not-a-type", errors[0])

    def test_nul_fabricated_tail_record_falls_back_to_structural_reads(self) -> None:
        """Round-8 review minor: a message tail carrying >=4 NUL bytes makes
        split("\\x00", 4) yield exactly 5 well-shaped fields, so the batched
        parser would trust a record fabricated from prose — whose attacker-
        chosen parent field even buys the merge skip — and never reach the
        structural fallback that validates the FULL subject. The lead field
        must look like a full git object id; a non-hex hash must send the
        whole stream to the structural reader, where the overlong subject is
        still rejected."""
        long_subject = "feat: " + "z" * 60
        raw_object = (
            "tree 0000000000000000000000000000000000000000\n"
            "author Test User <test@example.com> 0 +0000\n"
            "committer Test User <test@example.com> 0 +0000\n"
            "\n"
            f"{long_subject}\n"
        )
        batch = self.cat_file_batch_stream(
            [("0123456789abcdef0123456789abcdef01234567", raw_object)]
        )
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
            patch.object(
                validate_commit_msg.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    args=("git", "cat-file", "--batch"), returncode=0, stdout=batch
                ),
            ),
        ):
            git_mock.side_effect = [
                # batched stream: the final tail piece splits into exactly 5
                # fields, but its lead field is prose, not a git object id —
                # and its fabricated parents claim a merge.
                self.commit_record(
                    "0123456789abcdef0123456789abcdef01234567",
                    "parent",
                    "Test User",
                    "test@example.com",
                    "feat: a legitimate short subject",
                )
                + "\0".join(
                    (
                        "not-a-git-object-id",
                        "parent-one parent-two",
                        "Test User",
                        "test@example.com",
                        long_subject,
                    )
                )
                + "\x1e",
                # structural fallback commit list
                "0123456789abcdef0123456789abcdef01234567\n",
            ]
            errors = validate_commit_msg.validate_range("base", "head")
        # The fabricated record must not be trusted: the structural fallback
        # re-reads the real object and the overlong subject is still named.
        self.assertTrue(
            any("50 characters or fewer" in error for error in errors), errors
        )

    def test_hex_lead_fabricated_record_falls_back_to_structural_reads(self) -> None:
        """Round-9 review (reproduced false pass): the round-8 shape gate only
        rejects prose-tail fabrications whose lead is NOT an object id. A
        message embedding `\\x1e <40-hex> \\0 \\0 \\0 \\0` fabricates a
        WELL-SHAPED record - hex lead, attacker-chosen merge parents, and the
        real commit's subject survives only as the truncated prefix, so the
        >50-char gate passed on prose. The lead sequence must equal the
        message-free commit list, in order, or the stream goes to the
        structural reader (where the overlong subject is still named)."""
        long_subject = "feat: " + "z" * 60
        raw_object = (
            "tree 0000000000000000000000000000000000000000\n"
            "author Test User <test@example.com> 0 +0000\n"
            "committer Test User <test@example.com> 0 +0000\n"
            "\n"
            f"{long_subject}\n"
        )
        batch = self.cat_file_batch_stream(
            [("0123456789abcdef0123456789abcdef01234567", raw_object)]
        )
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
            patch.object(
                validate_commit_msg.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    args=("git", "cat-file", "--batch"), returncode=0, stdout=batch
                ),
            ),
        ):
            git_mock.side_effect = [
                # batched stream: the fabricated tail's lead IS a full object
                # id, so the shape gate alone cannot catch it - only the
                # lead-vs-id-list comparison can.
                self.commit_record(
                    "0123456789abcdef0123456789abcdef01234567",
                    "parent",
                    "Test User",
                    "test@example.com",
                    "feat: a legitimate short subject",
                )
                + "\0".join(
                    (
                        "ffffffffffffffffffffffffffffffffffffffff",
                        "parent-one parent-two",
                        "Test User",
                        "test@example.com",
                        long_subject,
                    )
                )
                + "\x1e",
                # id-list probe: the one stream no message byte can corrupt.
                # The structural fallback REUSES this fetched list (round-10:
                # the commits parameter is now wired at the call site) — a
                # re-fetch here would exhaust the side-effect list and error
                # this test, which is exactly the born-red shape for the
                # reuse wiring.
                "0123456789abcdef0123456789abcdef01234567\n",
            ]
            errors = validate_commit_msg.validate_range("base", "head")
        self.assertTrue(
            any("50 characters or fewer" in error for error in errors), errors
        )

    @staticmethod
    def _git_serving_id_list(record_text: str, lead: str):
        """validate_range probes the message-free id list (--format=%H) to
        judge the batched stream's lead sequence (round-9 review); every
        other git call is the batched record stream. Serve both."""
        def fake_git(*args: str) -> str:
            return f"{lead}\n" if "--format=%H" in args else record_text
        return fake_git

    @staticmethod
    def _plumb_history(repo: Path, subjects: list[bytes]) -> list[str]:
        """Real plumbing history (fast, no worktree churn): one root + a
        linear chain of commit-tree commits with the given raw messages."""
        env = dict(
            os.environ,
            GIT_AUTHOR_NAME="Test User",
            GIT_AUTHOR_EMAIL="test@example.com",
            GIT_COMMITTER_NAME="Test User",
            GIT_COMMITTER_EMAIL="test@example.com",
        )

        def git(*args: str, data: bytes | None = None) -> str:
            return subprocess.check_output(
                ("git", "-C", str(repo), *args), input=data, env=env
            ).decode("ascii").strip()

        git("init", "-q")
        tree = git("mktree", data=b"")
        oids: list[str] = []
        for index, subject in enumerate(subjects):
            args = ["commit-tree", tree] if index == 0 else ["commit-tree", tree, "-p", oids[-1]]
            oids.append(git(*args, data=subject))
        return oids

    def test_separator_fallback_keeps_spawn_count_bounded(self) -> None:
        """Round-4 review: the fallback spawned one log + one cat-file per
        commit, so a single commit embedding \\x1e in its message OR AUTHOR
        NAME forced 2 spawns per commit across the whole range (~34x at 2k
        commits, attacker-servable on a public PR gate). The batch
        replacement must keep the whole fallback at a bounded spawn count."""
        with tempfile.TemporaryDirectory() as directory, contextlib.chdir(directory):
            repo = Path(directory)
            subjects = [f"feat: step {index:03d} of the synthetic chain\n".encode()
                        for index in range(60)]
            subjects.append(
                b"feat: " + b"a" * 60 + b"\x1eJUNK-TAIL\n"  # nonconforming + separator
            )
            oids = self._plumb_history(repo, subjects)
            spawns: list[tuple[str, ...]] = []
            real_run = validate_commit_msg.subprocess.run
            real_output = validate_commit_msg.subprocess.check_output

            def counting_run(cmd, *args, **kwargs):
                if isinstance(cmd, tuple) and cmd and cmd[0] == "git":
                    spawns.append(tuple(cmd))
                return real_run(cmd, *args, **kwargs)

            def counting_output(cmd, *args, **kwargs):
                # 不在此处记录：check_output 内部会走被 counting_run 包住的
                # run——双记会把同一 spawn 计两次（round-10 评审：记录数 ≠
                # 真实 spawn 数）。真实计数只由 counting_run 收集。
                return real_output(cmd, *args, **kwargs)

            with (
                patch.object(validate_commit_msg.subprocess, "run", counting_run),
                patch.object(validate_commit_msg.subprocess, "check_output", counting_output),
            ):
                errors = validate_commit_msg.validate_range(f"{oids[0]}~1", oids[-1])
            # The faulty head is still named (fallback validates the same
            # commits), and the spawn count stays bounded — the old shape
            # paid 2 spawns x 61 commits on this exact history.
            self.assertTrue(
                any("50 characters or fewer" in error for error in errors), errors
            )
            self.assertLessEqual(len(spawns), 10, spawns)

    def test_raw_byte_commit_does_not_crash_the_gate(self) -> None:
        """Round-4 review: git accepts arbitrary bytes in commit objects and
        default fsck passes them; a strict UTF-8 decode turned such a push
        into a bare UnicodeDecodeError instead of a convention diagnostic.
        The commit must be handcrafted (hash-object, no encoding header):
        commit-tree declares an encoding and `git log` converts on output,
        which would hide the crash. The gate must stay fail-closed for the
        real fault (overlong description) while decoding survives the raw
        byte."""
        with tempfile.TemporaryDirectory() as directory, contextlib.chdir(directory):
            repo = Path(directory)
            oids = self._plumb_history(
                repo, [b"feat: first conforming commit of the raw byte chain\n"]
            )
            env = dict(
                os.environ,
                GIT_AUTHOR_NAME="Test User",
                GIT_AUTHOR_EMAIL="test@example.com",
                GIT_COMMITTER_NAME="Test User",
                GIT_COMMITTER_EMAIL="test@example.com",
            )
            content = (
                b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n"
                b"parent " + oids[0].encode("ascii") + b"\n"
                b"author Test User <test@example.com> 0 +0000\n"
                b"committer Test User <test@example.com> 0 +0000\n"
                b"\n"
                b"feat: " + b"x" * 60 + b"\xff\xfe\n"
            )
            head = subprocess.check_output(
                ("git", "hash-object", "-w", "-t", "commit", "--stdin"),
                input=content,
                env=env,
            ).decode("ascii").strip()
            errors = validate_commit_msg.validate_range(f"{oids[0]}~1", head)
            # The overlong description is named with the raw byte decoded
            # through, not a decode crash.
            self.assertTrue(
                any("50 characters or fewer" in error for error in errors), errors
            )
            self.assertTrue(errors[0].startswith(head[:12]), errors[0])

    def test_range_rejects_new_nonconforming_commit(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "fedcba9876543210fedcba9876543210fedcba98",
                "parent",
                "Test User",
                "test@example.com",
                "fix missing separator",
            ), "fedcba9876543210fedcba9876543210fedcba98")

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "69de49cc7d1d81159e219c3d6b6494f9fc6859a7",
                "parent",
                "dependabot[bot]",
                "49699333+dependabot[bot]@users.noreply.github.com",
                "chore(deps): bump dompurify from 3.4.2 to 3.4.12",
            ), "69de49cc7d1d81159e219c3d6b6494f9fc6859a7")

            self.assertEqual(validate_commit_msg.validate_range("base", "head"), [])

    def test_range_rejects_spoofed_bot_name(self) -> None:
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[True, True]
            ),
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "fedcba9876543210fedcba9876543210fedcba98",
                "parent",
                "dependabot[bot]",
                "attacker@example.com",
                "fix missing separator",
            ), "fedcba9876543210fedcba9876543210fedcba98")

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "0123456789abcdef0123456789abcdef01234567",
                "",  # grafted away at the shallow boundary
                "GitHub",
                "noreply@github.com",
                "Merge pull request #1 from branch",
            ), "0123456789abcdef0123456789abcdef01234567")

            self.assertEqual(
                validate_commit_msg.validate_range("missing-base", "head"), []
            )
        raw_parents.assert_called_once_with("0123456789abcdef0123456789abcdef01234567")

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
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "fedcba9876543210fedcba9876543210fedcba98",
                "parent",
                "Test User",
                "test@example.com",
                "fix missing separator",
            ), "fedcba9876543210fedcba9876543210fedcba98")

            errors = validate_commit_msg.validate_range("missing-base", "head")

        self.assertTrue(errors)
        self.assertIn("first line must be", errors[0])

    def test_shallow_in_depth_non_merge_never_probes_raw_parents(self) -> None:
        # round-7 review m-2: a shallow graft zeroes the ENTIRE parent list
        # only at the boundary; an in-depth commit carries its real parent
        # in %P. The old shape called _raw_parents for every record with <=1
        # %P parent — one cat-file spawn per commit, defeating the batched
        # spawn bound in exactly the mode the bound was written for
        # (measured: 503 spawns on a 500-commit shallow chain vs 5 in a
        # full clone — the round-9 lead probe added the one id-list call). The `not parents` guard bounds the probe to boundary
        # records without changing any verdict.
        with (
            patch.object(
                validate_commit_msg, "git_commit_exists", side_effect=[False, False]
            ),
            patch.object(
                validate_commit_msg, "_in_shallow_clone", return_value=True
            ),
            patch.object(validate_commit_msg, "_raw_parents") as raw_parents,
            patch.object(validate_commit_msg, "git") as git_mock,
        ):
            git_mock.side_effect = self._git_serving_id_list(self.commit_record(
                "a1b2c3d4e5f6a7b8a1b2c3d4e5f6a7b8a1b2c3d4",
                "parent",
                "Test User",
                "test@example.com",
                "fix real in-depth commit",
            ), "a1b2c3d4e5f6a7b8a1b2c3d4e5f6a7b8a1b2c3d4")

            errors = validate_commit_msg.validate_range("missing-base", "head")

        raw_parents.assert_not_called()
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
