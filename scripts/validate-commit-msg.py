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
# Full git object id as %H emits it: lowercase hex, SHA-1 (40) or SHA-256 (64).
GIT_OBJECT_ID_RE = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}")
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
    # Git breaks commit-message lines at \n only; str.splitlines() also
    # breaks at U+001C/001D/001E, U+0085, and U+2028/2029, so a subject
    # embedding one of those bytes passed the length gate on its short
    # prefix while git (and every consumer) sees one long line (round-6
    # review m-9). Split at the real line break; rstrip() drops a trailing
    # \r so CRLF messages keep their shape.
    return [line.rstrip() for line in raw.split("\n") if not line.startswith("#")]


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
    # errors="replace": git accepts arbitrary bytes in commit messages and
    # author names (default fsck passes them), and a strict decode crashed
    # the gate with a bare UnicodeDecodeError instead of a convention
    # diagnostic on such a push (round-4 review; still fail-closed for real
    # convention faults, readable now for raw-byte ones).
    return subprocess.check_output(
        ("git", *args), text=True, encoding="utf-8", errors="replace"
    ).strip()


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
    # round-7 review m-2 family: a raw-byte message file (a MERGE_MSG
    # produced from a raw-byte commit is producible via a merge) raised a
    # bare UnicodeDecodeError traceback on the hook path; fail as a named
    # validation error instead — same exit path as a content fault.
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        return [f"{path}: unreadable commit message file ({error})"]
    return validate_text(text, str(path))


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
        ("git", "cat-file", "commit", commit),
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    header = out.split("\n\n", 1)[0]
    return [line.split()[1] for line in header.splitlines() if line.startswith("parent ")]


def _batch_records(commit_log: str) -> list[tuple[str, str, str, str, str]] | None:
    """Split the batched log stream into record tuples, or None when any
    record is malformed. A message embedding the \x1e record separator
    splits its own record (r2 review minor: the batched stream then raised a
    bare RuntimeError instead of reporting the message fault). The lead
    field must look like the full object id %H emitted: a message tail with
    >=4 NUL bytes would otherwise split into exactly 5 fields and be
    trusted as a fabricated record — skipping the structural fallback whose
    size-exact re-read validates the FULL subject (round-8 review; current
    git refuses NUL-carrying objects, older gits did not)."""
    records: list[tuple[str, str, str, str, str]] = []
    for record in commit_log.split("\x1e"):
        record = record.strip("\r\n")
        if not record:
            continue
        fields = record.split("\x00", 4)
        if len(fields) != 5 or GIT_OBJECT_ID_RE.fullmatch(fields[0]) is None:
            return None
        records.append((fields[0], fields[1], fields[2], fields[3], fields[4]))
    return records


def _split_author_identity(author_line: str) -> tuple[str, str]:
    """`author Name With Spaces <email@host> ts tz` -> (name, email). Fields
    are parsed from the raw header (message-free), so a name or email
    embedding any framing byte stays inside its own object and cannot
    corrupt the record stream."""
    rest = author_line[len("author "):]
    open_angle = rest.rfind("<")
    close_angle = rest.rfind(">")
    if open_angle == -1 or close_angle == -1 or close_angle < open_angle:
        return rest.strip(), ""
    return rest[:open_angle].strip(), rest[open_angle + 1:close_angle]


def _commit_ids(revision: str, cutoff_known: bool) -> list[str]:
    """The message-free commit list for the revision, newest first — the
    only stream no message byte can corrupt."""
    args = ["log", "--format=%H", revision]
    if cutoff_known:
        args.extend(("--not", LEGACY_HISTORY_CUTOFF))
    return git(*args).split()


def _records_per_commit(
    revision: str, cutoff_known: bool, commits: list[str] | None = None
) -> list[tuple[str, str, str, str, str]]:
    """Structural fallback for separator-embedding fields: the commit list
    comes from a message-free format and every field is read from a single
    `git cat-file --batch` stream with size-exact framing, so no byte inside
    a message, name, or email can corrupt the record boundaries. The previous
    shape spawned one log + one cat-file per commit, so any commit whose
    message OR AUTHOR NAME embedded the \x1e separator forced 2 spawns per
    commit — ~34x the batched path at 2k commits, attacker-servable latency
    on a public repo's PR gate (round-4 review). Same commits, same fields."""
    if commits is None:
        commits = _commit_ids(revision, cutoff_known)
    if not commits:
        return []
    request = "".join(f"{commit}\n" for commit in commits)
    stream = subprocess.run(
        ("git", "cat-file", "--batch"),
        input=request.encode("utf-8"),
        stdout=subprocess.PIPE,
        check=True,
    ).stdout
    records: list[tuple[str, str, str, str, str]] = []
    cursor = 0
    try:
        for _ in commits:
            line_end = stream.index(b"\n", cursor)
            fields = stream[cursor:line_end].decode("ascii", errors="replace").split(" ")
            if len(fields) != 3:
                raise RuntimeError("unable to parse git cat-file batch output")
            size = int(fields[2])
            body_start = line_end + 1
            raw = stream[body_start:body_start + size].decode("utf-8", errors="replace")
            cursor = body_start + size + 1  # trailing LF framing the object
            header_part, _, message = raw.partition("\n\n")
            parents = [
                line.split()[1]
                for line in header_part.splitlines()
                if line.startswith("parent ")
            ]
            author_line = next(
                (
                    line
                    for line in header_part.splitlines()
                    if line.startswith("author ")
                ),
                "",
            )
            name, email = _split_author_identity(author_line)
            records.append((fields[0], " ".join(parents), name, email, message))
    except (ValueError, IndexError) as exc:
        raise RuntimeError(
            "unable to parse git cat-file batch output for commit validation"
        ) from exc
    return records


def validate_range(base: str, head: str) -> list[str]:
    # Probed once and threaded through both consumers (round-7 review nit:
    # the missing-base branch and the per-record loop each called
    # _in_shallow_clone, costing a redundant rev-parse spawn).
    shallow = _in_shallow_clone()
    if git_commit_exists(base):
        revision = f"{base}..{head}"
    elif shallow:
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
    # `shallow` was probed at the top of validate_range (single rev-parse).

    records = _batch_records(commit_log)
    commit_ids = None
    if records is not None:
        # The round-8 shape gate stops prose-tail fabrications whose lead is
        # not an object id, but a message embedding `\x1e <40-hex> \0 \0
        # \0 \0` still fabricates a WELL-SHAPED record with attacker-chosen
        # parents — and the real commit's subject line keeps only its
        # truncated prefix (round-9 review, reproduced false pass). The lead
        # sequence itself is checkable against the one stream no message
        # byte can corrupt: it must equal the message-free commit list for
        # this revision, in order, or the whole stream goes to the
        # structural reader.
        commit_ids = _commit_ids(revision, cutoff_known)
        if [record[0] for record in records] != commit_ids:
            records = None
    if records is None:
        # A message embedding the \x1e separator corrupts the batched
        # framing; re-read structurally (fail-closed both ways — the
        # fallback validates the same commits and surfaces the real
        # message fault instead of a parse RuntimeError). The lead check
        # already fetched the message-free commit list when the records
        # were well-shaped — hand it over instead of spawning a second
        # id-list probe on the adversarial path (round-10 review: the
        # commits parameter existed but no caller passed it, so the
        # round-9 message's "reuses the fetched list" was not true at
        # the call site).
        records = _records_per_commit(revision, cutoff_known, commits=commit_ids)

    for commit, parents, author_name, author_email, raw in records:
        if len(parents.split()) > 1:
            continue
        if shallow and not parents and len(_raw_parents(commit)) > 1:
            # Shallow boundary: %P was grafted to empty even though the raw
            # object is a merge — keep the merge exemption (round-12 review).
            # The `not parents` guard (round-7 review m-2) bounds the
            # _raw_parents spawn to boundary records only: a shallow graft
            # zeroes the ENTIRE parent list, so an in-depth non-merge commit
            # carries its real (single) parent in %P and needs no probe —
            # calling _raw_parents there reintroduced one cat-file spawn per
            # commit and defeated the batched-log spawn bound in exactly the
            # mode the bound was written for.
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
