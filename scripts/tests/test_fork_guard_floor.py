"""fork-guard.sh 下限与登记数组的一致性守卫。

钉死:
1. 每层下限的条件、成功消息、失败消息使用同一个数字,且指纹层条件行精确
   等于 `if [[ "$fingerprint_total" -ge N ]]; then`(禁止 `|| 1 -eq 1` 旁路)。
2. 指纹数组通过干净的 bash 子进程实际解析(与 fork-guard.sh 同一个 bash
   数组语法/求值器),不靠 Python 正则逐行猜测引号形状:取消引号、漏收尾引号
   等写法会让 bash 解析失败或产生非 4 字段条目,直接转红。
3. 登记数组长度 == REGISTERED_FINGERPRINT_FLOOR;`line:` 前缀的整行锚点
   在目标文件中恰好命中 1 个完整行(与守卫的 `grep -Fxc` 判定一致)。

历史:round-3 B2(#484)只改消息不改条件的回归;#963 round-9/10 双下限;
#963 Blocker 3 修复原先绕过 bash 的逐行 regex 抓取和未比较的数组长度。
"""

import os
import re
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FORK_GUARD = ROOT / "scripts" / "fork-guard.sh"

# 当前登记下限(main @ c08c8c022 起 docs/fork-modifications.md 登记为 64)。
REGISTERED_FLOOR = 64

# 指纹层总数下限:#963 修复波次提升到 459,#977 叠加自身 2 条后为精确登记数 461
# (fork-guard.sh 字面量、本常量、docs/fork-modifications.md 三处同步)。
REGISTERED_FINGERPRINT_FLOOR = 461


def _extract_array_block(text):
    matches = list(re.finditer(r"^fingerprints=\(\n.*?^\)$", text, re.S | re.M))
    if len(matches) != 1:
        raise AssertionError(
            f"expected exactly one top-level fingerprints=( ...) block, got {len(matches)}"
        )
    return matches[0].group(0)


def _parse_register_rows(text):
    """用 bash 自身解析 fingerprints 数组,返回 (bash_count, rows)。"""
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
        content = target.read_text(encoding="utf-8")
        if pat.startswith("line:"):
            needle = pat[len("line:"):]
            if not needle.strip():
                raise AssertionError(f"blank line: needle in {desc}")
            exact_count = sum(1 for line in content.splitlines() if line == needle)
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


def _assert_fingerprint_floor_condition(text, registered_floor):
    lines = [
        line for line in text.splitlines()
        if 'fingerprint_total" -ge' in line and not line.lstrip().startswith("#")
    ]
    expected = f'if [[ "$fingerprint_total" -ge {registered_floor} ]]; then'
    if lines != [expected]:
        raise AssertionError(f"fingerprint floor condition must be exactly {expected!r}, got {lines}")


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
        self.assertIsNotNone(condition, f"fork-guard.sh 缺少{label}下限条件")
        floor = int(condition.group(1))
        self.assertEqual(floor, registered_floor)
        messages = re.findall(success_pattern, text)
        self.assertTrue(messages, f"缺少{label}下限成功消息")
        for number in messages:
            self.assertEqual(int(number), floor)
        failure = re.search(failure_pattern, text)
        self.assertIsNotNone(failure, f"缺少{label}下限失败消息")
        self.assertEqual(int(failure.group(1)), floor)

    def test_floor_is_enforced_and_consistent(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        self._assert_floor_triplet(
            text,
            r'forkguard_count" -ge (\d+)',
            r"至少保留 (\d+) 条独立 forkguard",
            r"登记下限为 (\d+)",
            REGISTERED_FLOOR,
            "forkguard 行为名",
        )

    def test_fingerprint_floor_is_enforced_and_consistent(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        self._assert_floor_triplet(
            text,
            r'fingerprint_total" -ge (\d+)',
            r"至少保留 (\d+) 条登记锚点",
            r"低于登记下限 (\d+)",
            REGISTERED_FINGERPRINT_FLOOR,
            "指纹层",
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


class ForkGuardRegisterRowsTest(unittest.TestCase):
    def test_register_rows_are_well_formed_and_unique(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        bash_count, rows = _parse_register_rows(text)
        self.assertEqual(bash_count, len(rows))
        _validate_register_rows(rows, REGISTERED_FINGERPRINT_FLOOR)


if __name__ == "__main__":
    unittest.main()
