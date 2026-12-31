"""Consistency guard for the fork-guard.sh floors and its registration array.

Pins:
1. Every floor's condition, success message and failure message share one
   number, and the fingerprint-layer condition line is exactly
   `if [[ "$fingerprint_total" -ge N ]]; then` (a `|| 1 -eq 1` bypass is
   forbidden). The 64-name forkguard floor condition is pinned to the exact
   `if [[ "$forkguard_count" -ge 64 ]]; then` line the same way.
2. The fingerprints array is actually parsed by a clean bash subprocess
   (the same bash array syntax/evaluator as fork-guard.sh) instead of
   guessing quote shapes line-by-line with Python regexes: spellings such
   as unopened quotes or a missing closing quote make bash parsing fail or
   produce non-4-field entries, turning red immediately.
3. Registration array length == REGISTERED_FINGERPRINT_FLOOR; a `line:`
   prefixed full-line anchor hits exactly 1 full line in its target file
   after stripping one trailing CR per LF-delimited line (matching the
   guard's CRLF-tolerant `sed 's/\r$//' | grep -Fxc` verdict).
4. The self-check block and its surrounding fixed anchors are pinned as one
   exact contiguous needle appearing once in fork-guard.sh, verified by
   child-process bash wrap/syntax-error mutants.

History: round-3 B2 (#484) regression that changed the message but not the
condition; #963 round-9/10 dual floors; #963 Blocker 3 fixed the previous
bash-bypassing line-wise regex scraping and the never-compared array
length.
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FORK_GUARD = ROOT / "scripts" / "fork-guard.sh"

# Current registered floor (64, registered in docs/fork-modifications.md
# since main @ c08c8c022).
REGISTERED_FLOOR = 64

# Fingerprint-layer total floor: #963 review-fix waves raised it from 364 to
# 459, #963's final wave adds 6 for the current exact registered count 465,
# and #977 adds 2 more for the current exact registered count 467
# (kept in sync across the fork-guard.sh literal, this constant and
# docs/fork-modifications.md).
REGISTERED_FINGERPRINT_FLOOR = 467


def _extract_array_block(text):
    matches = list(re.finditer(r"^fingerprints=\(\n.*?^\)$", text, re.S | re.M))
    if len(matches) != 1:
        raise AssertionError(
            f"expected exactly one top-level fingerprints=( ...) block, got {len(matches)}"
        )
    return matches[0].group(0)


def _parse_register_rows(text):
    """Parse the fingerprints array with bash itself; return (bash_count, rows)."""
    block = _extract_array_block(text)
    script = (
        "set -euo pipefail\n"
        + block
        + '\nprintf "%s\\0" "${#fingerprints[@]}"\n'
        + 'printf "%s\\0" "${fingerprints[@]}"\n'
    )
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
    proc = subprocess.run(
        ["bash", "--noprofile", "--norc", "-c", script],
        capture_output=True,
        env=env,
        timeout=30,
    )
    if proc.returncode != 0:
        raise AssertionError(
            "bash could not parse fingerprints array: " + proc.stderr.decode("utf-8", "replace")
        )
    tokens = proc.stdout.split(b"\0")
    if not tokens or tokens[-1] != b"":
        raise AssertionError("bash array output missing trailing NUL")
    values = [tok.decode("utf-8") for tok in tokens[:-1]]
    if not values:
        raise AssertionError("bash array output missing count token")
    bash_count = int(values[0])
    rows_raw = values[1:]
    if bash_count != len(rows_raw):
        raise AssertionError(f"bash array count {bash_count} != parsed {len(rows_raw)}")
    rows = [entry.split("|") for entry in rows_raw]
    return bash_count, rows


def _validate_register_rows(rows, floor=REGISTERED_FINGERPRINT_FLOOR):
    if len(rows) != floor:
        raise AssertionError(f"len(rows)={len(rows)} must equal floor {floor}")
    if not rows:
        raise AssertionError("fingerprints array is empty")
    seen = set()
    for fields in rows:
        if len(fields) != 4:
            raise AssertionError(f"row must be 4 pipe-free fields: {fields!r}")
        theme, desc, rel_file, pat = fields
        if not theme or not desc.strip():
            raise AssertionError(f"missing theme/description: {fields!r}")
        target = ROOT / rel_file
        if not target.is_file():
            raise AssertionError(f"fingerprint target missing: {rel_file}")
        with target.open("r", encoding="utf-8", newline="") as fh:
            content = fh.read()
        if pat.startswith("line:"):
            needle = pat[len("line:"):]
            if not needle.strip():
                raise AssertionError(f"blank line: needle in {desc}")
            exact_count = _exact_line_count(content, needle)
            if exact_count != 1:
                raise AssertionError(
                    f"line: needle must match exactly one full line ({exact_count}x): {needle!r}"
                )
        else:
            if not pat or not pat.strip():
                raise AssertionError(f"blank pattern in {desc}")
            hits = content.count(pat)
            if hits < 1:
                raise AssertionError(f"needle missing in {rel_file}: {pat!r}")
            if theme == "APP" and rel_file.startswith("pinvou3-app/scripts/") and hits != 1:
                raise AssertionError(
                    f"script APP needle must be content-unique ({hits}x): {pat!r}"
                )
        key = (rel_file, pat)
        if key in seen:
            raise AssertionError(f"duplicate fingerprint needle: {key}")
        seen.add(key)


def _exact_line_count(raw_text, needle):
    return sum(
        1 for line in raw_text.split("\n")
        if (line[:-1] if line.endswith("\r") else line) == needle
    )


def _assert_exact_floor_condition(text, variable, registered_floor):
    lines = [
        line for line in text.splitlines()
        if f'{variable}" -ge' in line and not line.lstrip().startswith("#")
    ]
    expected = f'if [[ "${variable}" -ge {registered_floor} ]]; then'
    if lines != [expected]:
        raise AssertionError(f"{variable} floor condition must be exactly {expected!r}, got {lines}")


def _assert_fingerprint_floor_condition(text, registered_floor):
    _assert_exact_floor_condition(text, "fingerprint_total", registered_floor)


class ForkGuardFloorTest(unittest.TestCase):
    def _assert_floor_triplet(
        self,
        text,
        condition_pattern,
        success_pattern,
        failure_pattern,
        registered_floor,
        label,
    ):
        condition = re.search(condition_pattern, text)
        self.assertIsNotNone(condition, f"fork-guard.sh is missing the {label} floor condition")
        floor = int(condition.group(1))
        self.assertEqual(floor, registered_floor)
        messages = re.findall(success_pattern, text)
        self.assertTrue(messages, f"missing the {label} floor success message")
        for number in messages:
            self.assertEqual(int(number), floor)
        failure = re.search(failure_pattern, text)
        self.assertIsNotNone(failure, f"missing the {label} floor failure message")
        self.assertEqual(int(failure.group(1)), floor)

    def test_floor_is_enforced_and_consistent(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        self._assert_floor_triplet(
            text,
            r'forkguard_count" -ge (\d+)',
            r"至少保留 (\d+) 条独立 forkguard",
            r"登记下限为 (\d+)",
            REGISTERED_FLOOR,
            "forkguard behavior names",
        )
        _assert_exact_floor_condition(text, "forkguard_count", REGISTERED_FLOOR)

    def test_fingerprint_floor_is_enforced_and_consistent(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        self._assert_floor_triplet(
            text,
            r'fingerprint_total" -ge (\d+)',
            r"keeps at least (\d+) registered anchors",
            r"below the registered floor of (\d+)",
            REGISTERED_FINGERPRINT_FLOOR,
            "fingerprint layer",
        )
        _assert_fingerprint_floor_condition(text, REGISTERED_FINGERPRINT_FLOOR)

    def test_fingerprint_floor_block_behavior_rejects_below_floor(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        start = text.index('fingerprint_total="${#fingerprints[@]}"')
        end = text.index("\nfi\n", start) + len("\nfi\n")
        block = text[start:end]
        for count, expected_fail in (
            (REGISTERED_FINGERPRINT_FLOOR - 1, 1),
            (REGISTERED_FINGERPRINT_FLOOR, 0),
            (REGISTERED_FINGERPRINT_FLOOR + 1, 0),
        ):
            script = (
                "set -uo pipefail\nfail=0\ngreen(){ :; }\nred(){ :; }\n"
                + "fingerprints=(" + " ".join(["x"] * count) + ")\n"
                + block
                + '\nprintf "FAIL=%s\\n" "$fail"\n'
            )
            proc = subprocess.run(
                ["bash", "--noprofile", "--norc", "-c", script],
                capture_output=True,
                text=True,
                timeout=15,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn(f"FAIL={expected_fail}", proc.stdout)

    def test_floor_guard_rejects_parser_and_condition_mutants(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        with self.assertRaises(AssertionError):
            _parse_register_rows(text.replace('  "APP|', "  APP|", 1))
        bash_count, rows = _parse_register_rows(text)
        self.assertEqual(bash_count, len(rows))
        _validate_register_rows(rows)
        with self.assertRaises(AssertionError):
            _validate_register_rows(rows[:-1])
        with self.assertRaises(AssertionError):
            _validate_register_rows(rows + [rows[0]])
        mutant = text.replace(
            f'if [[ "$fingerprint_total" -ge {REGISTERED_FINGERPRINT_FLOOR} ]]; then',
            f'if [[ "$fingerprint_total" -ge {REGISTERED_FINGERPRINT_FLOOR} || 1 -eq 1 ]]; then',
            1,
        )
        self.assertNotEqual(mutant, text)
        with self.assertRaises(AssertionError):
            _assert_fingerprint_floor_condition(mutant, REGISTERED_FINGERPRINT_FLOOR)
        name_condition = f'if [[ "$forkguard_count" -ge {REGISTERED_FLOOR} ]]; then'
        self.assertIn(name_condition, text)
        for bypass in (
            f'if [[ "$forkguard_count" -ge {REGISTERED_FLOOR} || 1 -eq 1 ]]; then',
            f'if [[ 1 -eq 1 || "$forkguard_count" -ge {REGISTERED_FLOOR} ]]; then',
        ):
            with self.subTest(bypass=bypass):
                with self.assertRaises(AssertionError):
                    _assert_exact_floor_condition(
                        text.replace(name_condition, bypass, 1),
                        "forkguard_count",
                        REGISTERED_FLOOR,
                    )
        with self.assertRaises(AssertionError):
            _assert_fingerprint_floor_condition(
                text.replace(
                    f'if [[ "$fingerprint_total" -ge {REGISTERED_FINGERPRINT_FLOOR} ]]; then',
                    f'if [[ 1 -eq 1 || "$fingerprint_total" -ge {REGISTERED_FINGERPRINT_FLOOR} ]]; then',
                    1,
                ),
                REGISTERED_FINGERPRINT_FLOOR,
            )

class ForkGuardRegisterRowsTest(unittest.TestCase):
    def test_register_rows_are_well_formed_and_unique(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        bash_count, rows = _parse_register_rows(text)
        self.assertEqual(bash_count, len(rows))
        _validate_register_rows(rows, REGISTERED_FINGERPRINT_FLOOR)


class ForkGuardSelfCheckAndCrlfTest(unittest.TestCase):

    def test_line_exact_matching_is_crlf_tolerant_in_guard(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        start = text.index('    exact_hits="$(sed ')
        end = text.index("  elif grep -qF", start)
        branch = text[start:end]
        self.assertIn("grep -Fxc", branch)
        self.assertIn("s/\\r$//", branch)

        needle = "  exact[1].value*  "
        cases = [
            ("lf exact", (needle + "\nother\n").encode("utf-8"), needle, 0),
            ("crlf exact", (needle + "\r\nother\r\n").encode("utf-8"), needle, 0),
            (
                "crlf last line without LF",
                ("other\r\n" + needle + "\r").encode("utf-8"),
                needle,
                0,
            ),
            (
                "crlf wrong leading indent",
                ("  other\r\n " + needle.lstrip() + "\r\n").encode("utf-8"),
                needle,
                1,
            ),
            (
                "crlf extra trailing char",
                (needle + "x\r\nother\r\n").encode("utf-8"),
                needle,
                1,
            ),
            (
                "crlf trailing space preserved",
                (needle + " \r\nother\r\n").encode("utf-8"),
                needle,
                1,
            ),
            (
                "crlf duplicate line",
                (needle + "\r\n" + needle + "\r\n").encode("utf-8"),
                needle,
                1,
            ),
            (
                "pattern is literal not regex",
                ("  exact[1].value*  \r\n  exactX1YvalueZ  \r\n").encode("utf-8"),
                needle,
                0,
            ),
            (
                "regex-like text does not match literal needle",
                ("  exactX1YvalueZ  \r\n").encode("utf-8"),
                needle,
                1,
            ),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "fixture.txt"
            for label, payload, pat, expected_fail in cases:
                with self.subTest(case=label):
                    target.write_bytes(payload)
                    raw_text = payload.decode("utf-8")
                    self.assertEqual(_exact_line_count(raw_text, pat) == 1, expected_fail == 0)
                    script = (
                        "set -uo pipefail\n"
                        "fail=0\ntheme=T\ndesc=case\n"
                        "green(){ :; }\nred(){ :; }\n"
                        'REPO="$1"\nfile="$2"\npat="$3"\n'
                        + branch
                        + 'printf "FAIL=%s\\n" "$fail"\n'
                    )
                    proc = subprocess.run(
                        [
                            "bash", "--noprofile", "--norc", "-c", script,
                            "bash", tmp, "fixture.txt", pat,
                        ],
                        capture_output=True,
                        text=True,
                        timeout=15,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    self.assertIn(f"FAIL={expected_fail}\n", proc.stdout)

    def _run_guard_script_mutant(self, content):
        with tempfile.TemporaryDirectory() as tmp:
            script_path = Path(tmp) / "scripts" / "fork-guard.sh"
            script_path.parent.mkdir(parents=True)
            script_path.write_bytes(content.encode("utf-8"))
            return subprocess.run(
                ["bash", "--noprofile", "--norc", str(script_path), "--fast"],
                cwd=tmp,
                env={"PATH": os.environ.get("PATH", "/usr/bin:/bin")},
                capture_output=True,
                text=True,
                timeout=30,
            )

    def test_self_check_needle_is_unique_contiguous_span(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        assignments = re.findall(r"^self_check_needle=.*$", text, re.M)
        self.assertEqual(len(assignments), 1)
        proc = subprocess.run(
            ["bash", "--noprofile", "--norc", "-c",
             assignments[0] + '\nprintf "%s" "$self_check_needle"\n'],
            capture_output=True,
            timeout=15,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        needle = proc.stdout.decode("utf-8")
        self.assertEqual(text.count(needle), 1)
        self.assertTrue(needle.startswith("# Self-check:"))
        self.assertTrue(
            needle.endswith(
                'actual_head="$(git -C "$CODEWHALE" rev-parse HEAD 2>/dev/null || true)"'
            )
        )
        for fragment in (
            'if ! bash -n "$BASH_SOURCE" 2>/dev/null; then',
            "fail=0",
            'bold "── Layer 0: v0.9.12 registered maintenance topology ──"',
        ):
            self.assertIn(fragment, needle)
        pin_line = 'if [[ "$self_check_file" != *"$self_check_needle"* ]]; then'
        self.assertNotIn(pin_line, needle)
        self.assertLess(text.index(pin_line), text.index(needle))

    def test_self_check_rejects_wrap_mutants_with_trailing_syntax_error(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        starts = re.findall(r'^if ! bash -n "\$BASH_SOURCE" 2>/dev/null; then$', text, re.M)
        self.assertEqual(len(starts), 1)
        comment_anchor = "# Self-check: if the fingerprints array quoting is ever corrupted (a\n"
        anchor_pos = text.index(comment_anchor)
        fail_pos = text.index("fail=0\n", anchor_pos) + len("fail=0\n")
        core_start = re.search(
            r'^if ! bash -n "\$BASH_SOURCE" 2>/dev/null; then$', text, re.M
        ).start()
        core_block = text[core_start:fail_pos]
        span_from_anchor = text[anchor_pos:fail_pos]
        tail_anchor = 'bold "── Layer 0: v0.9.12 registered maintenance topology ──"\n'
        self.assertIn(tail_anchor, text[fail_pos:])

        syntax_tail = '\nexit "$fail"\nfingerprints=(\n  "x"))\n'

        control = self._run_guard_script_mutant(text + syntax_tail)
        self.assertNotEqual(control.returncode, 0, control.stdout)
        self.assertIn("failed its own syntax parse", control.stdout)

        mutants = {
            "if false parse span": text[:core_start] + (
                "if false; then\n" + core_block + "fi\nfail=0\n"
            ) + text[fail_pos:],
            "function parse span": text[:core_start] + (
                "dead_parse() {\n" + core_block + "}\nfail=0\n"
            ) + text[fail_pos:],
            "if false from comment anchor": text[:anchor_pos] + (
                "if false; then\n" + span_from_anchor + "fi\nfail=0\n"
            ) + text[fail_pos:],
            "function from comment anchor": text[:anchor_pos] + (
                "dead_guard() {\n" + span_from_anchor + "}\nfail=0\n"
            ) + text[fail_pos:],
        }
        self.assertEqual(text.count("fail=0\n"), 1)
        for label, replaced in mutants.items():
            with self.subTest(mutant=label):
                result = self._run_guard_script_mutant(replaced + syntax_tail)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("self-check block was rewritten", result.stdout)
                self.assertNotIn("syntax self-check keeps corruption loud", result.stdout)


if __name__ == "__main__":
    unittest.main()
