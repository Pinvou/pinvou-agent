#!/usr/bin/env python3
"""Validate commit messages against the pinvou3 mandatory convention."""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path


ALLOWED_TYPES = (
    "feat",
    "fix",
    "refactor",
    "perf",
    "docs",
    "style",
    "test",
    "build",
    "ci",
    "chore",
    "revert",
)

SUBJECT_RE = re.compile(
    r"^(?P<type>{types})(?:\((?P<scope>[^()\s:]+)\))?(?P<breaking>!)?: (?P<desc>.+)$".format(
        types="|".join(ALLOWED_TYPES)
    )
)

GITHUB_PR_SUFFIX_RE = re.compile(r" \(#\d+\)$")
PROHIBITED_DESCRIPTIONS = {
    "update",
    "fix bug",
    "modify code",
    "test",
    "修改代码",
    "测试",
}
FORBIDDEN_ENDING_PUNCTUATION = set("。.，,；;、！!？?：:")
# Description-group limit (the full subject can reach ~88 with the type/scope
# prefix; CONTRIBUTING.md and docs/commit-message-convention.md state 72).
MAX_DESCRIPTION_CHARS = 72
DOC_PATH = "docs/commit-message-convention.md"
# #235 introduced this gate on main. Older Windows branch history remains
# grandfathered so generated merge commits and pre-gate commits do not fail main.
LEGACY_HISTORY_CUTOFF = "deae3ca0141390c06e14aa93610645088b8966d4"
TRUSTED_BOT_AUTHORS = {
    (
        "dependabot[bot]",
        "49699333+dependabot[bot]@users.noreply.github.com",
    ),
    (
        "github-actions[bot]",
        "41898282+github-actions[bot]@users.noreply.github.com",
    ),
}


def clean_commit_message(raw: str) -> list[str]:
    return [line.rstrip() for line in raw.splitlines() if not line.startswith("#")]


def first_subject(raw: str) -> str:
    for line in clean_commit_message(raw):
        if line.strip():
            return line.lstrip("\ufeff")
    return ""


def validate_text(raw: str, label: str) -> list[str]:
    subject = first_subject(raw)
    errors: list[str] = []

    if not subject:
        return [f"{label}: commit message is empty"]

    match = SUBJECT_RE.match(subject)
    if not match:
        return [
            f"{label}: first line must be '<type>(<scope>): <description>'",
            f"  allowed types: {', '.join(ALLOWED_TYPES)}",
            f"  example: fix(installer): preserve runtime resources",
            f"  actual: {subject}",
        ]

    desc = match.group("desc")
    semantic_desc = GITHUB_PR_SUFFIX_RE.sub("", desc)
    normalized_desc = semantic_desc.strip().lower()

    if semantic_desc != semantic_desc.strip():
        errors.append(f"{label}: description must not start or end with whitespace")

    if len(semantic_desc) > MAX_DESCRIPTION_CHARS:
        errors.append(
            f"{label}: description must be {MAX_DESCRIPTION_CHARS} characters or fewer, got {len(semantic_desc)}"
        )

    if not any(char.isalpha() for char in semantic_desc):
        errors.append(f"{label}: description must contain a letter")

    if semantic_desc and semantic_desc[-1] in FORBIDDEN_ENDING_PUNCTUATION:
        errors.append(f"{label}: description must not end with punctuation")

    if normalized_desc in PROHIBITED_DESCRIPTIONS:
        errors.append(f"{label}: description is too vague: {semantic_desc}")

    return errors


def git(*args: str) -> str:
    return subprocess.check_output(("git", *args), text=True, encoding="utf-8").strip()


def git_commit_exists(revision: str) -> bool:
    return (
        subprocess.run(
            ("git", "cat-file", "-e", f"{revision}^{{commit}}"),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        ).returncode
        == 0
    )


def validate_file(path: Path) -> list[str]:
    return validate_text(path.read_text(encoding="utf-8"), str(path))


def _in_shallow_clone() -> bool:
    """True when this checkout is a shallow clone. At a shallow boundary git
    grafts the boundary commit's parent links away: `git log --format=%P`
    reports NO parents even for a merge (verified on a depth-1 clone of a
    merge head, while `git cat-file` shows both), which would strip a merge
    head of its merge exemption and validate a GitHub auto-merge commit's
    subject. Uses subprocess directly (not the mockable `git` helper)
    so the merge-detection fast path stays testable without git mocking;
    round-12 review."""
    probe = subprocess.run(
        # --git-path (not --git-dir + join): in a linked worktree the
        # per-worktree .git dir is where `shallow` lives only when git says
        # so — joining the worktree git-dir missed a shallow file recorded
        # in the common dir (round-13 review: false-red direction, shallow
        # worktrees lost the merge exemption).
        ("git", "rev-parse", "--git-path", "shallow"),
        capture_output=True,
        text=True,
        check=False,
    )
    if probe.returncode != 0:
        return False
    return os.path.isfile(probe.stdout.strip())


def _raw_parents(commit: str) -> list[str]:
    """Parent hashes read from the RAW commit object via cat-file — the
    only graft-free source at a shallow boundary (see _in_shallow_clone).
    Only called when a shallow clone was detected, so full clones pay
    nothing. Only the commit HEADER (before the first blank line) is
    scanned: a body line starting with `parent ` is prose, and counting it
    made a forged body line exempt a non-merge commit from the subject
    checks entirely (round-13 review, false-pass direction)."""
    out = subprocess.check_output(
        ("git", "cat-file", "commit", commit), text=True, encoding="utf-8"
    )
    header = out.split("\n\n", 1)[0]
    return [line.split()[1] for line in header.splitlines() if line.startswith("parent ")]


def _batch_records(commit_log: str) -> list[tuple[str, str, str, str, str]] | None:
    """Split the batched log stream into record tuples, or None when any
    record is malformed. A message embedding the \x1e record separator
    splits its own record (r2 review minor: the batched stream then raised a
    bare RuntimeError instead of reporting the message fault)."""
    records: list[tuple[str, str, str, str, str]] = []
    for record in commit_log.split("\x1e"):
        record = record.strip("\r\n")
        if not record:
            continue
        fields = record.split("\x00", 4)
        if len(fields) != 5:
            return None
        records.append((fields[0], fields[1], fields[2], fields[3], fields[4]))
    return records


def _records_per_commit(revision: str, cutoff_known: bool) -> list[tuple[str, str, str, str, str]]:
    """Structural fallback for separator-embedding messages: the commit list
    comes from a message-free format and each body is read from the raw
    object, so no in-message byte can corrupt the framing. Same commits, same
    fields as the batched path."""
    args = ["log", "--format=%H", revision]
    if cutoff_known:
        args.extend(("--not", LEGACY_HISTORY_CUTOFF))
    records: list[tuple[str, str, str, str, str]] = []
    for commit in git(*args).split():
        meta = git("log", "-1", "--format=%H%x00%P%x00%an%x00%ae", commit).split("\x00")
        if len(meta) != 4:
            raise RuntimeError("unable to parse git log output for commit validation")
        raw = subprocess.check_output(
            ("git", "cat-file", "commit", commit), text=True, encoding="utf-8"
        ).partition("\n\n")[2]
        records.append((meta[0], meta[1], meta[2], meta[3], raw))
    return records


def validate_range(base: str, head: str) -> list[str]:
    if git_commit_exists(base):
        revision = f"{base}..{head}"
    elif _in_shallow_clone():
        # Shallow clones may not have the base or the legacy cutoff object;
        # fall back to the `head^!` revision (head with all parents excluded
        # — exactly the one commit) rather than letting `git log` fail on a
        # missing revision. A bare `head` would walk every grafted ancestor
        # and, when the cutoff object is missing too, mis-flag old
        # nonconforming commits the cutoff would have grandfathered; `^!`
        # validates head alone in both subcases. `^!` also works on a
        # parentless root commit (verified: selects the root alone).
        revision = f"{head}^!"
    else:
        # Full clone with a missing base ref: keep validating the whole
        # reachable lineage (the legacy cutoff, present in a full clone,
        # prunes the grandfathered region). `head^!` here would silently
        # narrow the gate to the single head commit whenever the base ref
        # is misconfigured, hiding every other nonconforming commit in the
        # range (round-3 review minor).
        revision = head
    cutoff_known = git_commit_exists(LEGACY_HISTORY_CUTOFF)
    log_args = [
        "log",
        "--format=%H%x00%P%x00%an%x00%ae%x00%B%x1e",
        revision,
    ]
    if cutoff_known:
        log_args.extend(("--not", LEGACY_HISTORY_CUTOFF))
    commit_log = git(*log_args)
    errors: list[str] = []
    shallow = _in_shallow_clone()

    records = _batch_records(commit_log)
    if records is None:
        # A message embedding the \x1e separator corrupts the batched
        # framing; re-read structurally (fail-closed both ways — the
        # fallback validates the same commits and surfaces the real
        # message fault instead of a parse RuntimeError).
        records = _records_per_commit(revision, cutoff_known)

    for commit, parents, author_name, author_email, raw in records:
        if len(parents.split()) > 1:
            continue
        if shallow and len(_raw_parents(commit)) > 1:
            # Shallow boundary: %P was grafted to empty even though the raw
            # object is a merge — keep the merge exemption (round-12 review).
            continue
        if (author_name, author_email) in TRUSTED_BOT_AUTHORS:
            continue
        label = f"{commit[:12]} {first_subject(raw)}"
        errors.extend(validate_text(raw, label))

    return errors


def main() -> int:
    parser = argparse.ArgumentParser(
        description=f"Validate commit messages. See {DOC_PATH}."
    )
    parser.add_argument("message_file", nargs="?", type=Path)
    parser.add_argument("--range", nargs=2, metavar=("BASE", "HEAD"))
    args = parser.parse_args()

    if bool(args.message_file) == bool(args.range):
        parser.error("provide either a commit message file or --range BASE HEAD")

    errors = validate_range(*args.range) if args.range else validate_file(args.message_file)

    if errors:
        print("Commit message does not follow the mandatory Pinvou Agent convention.", file=sys.stderr)
        print(f"See {DOC_PATH}", file=sys.stderr)
        for error in errors:
            print(f"- {error}", file=sys.stderr)
        return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
