"""fork-guard.sh 行为名下限的一致性守卫。

钉死:条件里的下限、成功消息、失败消息三处必须是同一个数字
(评审 #484 round-3 B2 的教训——只改消息字符串不改 `-ge` 条件的回归
让删行为名仍然绿灯)。历史备注:该测试曾随 96 下限的废弃谱系撰写;
rebase 到 #721 后的 main 起,登记下限按 main 的 64 执行(round-47 B1:
钉值未随"随 main 骑行"同步,是当时唯一让 CI 常红的自红测试)。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FORK_GUARD = ROOT / "scripts" / "fork-guard.sh"

# 当前登记下限(main @ c08c8c022 起 docs/fork-modifications.md 登记为 64;
# 随 fork 登记同步推进)。
REGISTERED_FLOOR = 64


class ForkGuardFloorTest(unittest.TestCase):
    def test_floor_is_enforced_and_consistent(self):
        text = FORK_GUARD.read_text(encoding="utf-8")
        condition = re.search(r'forkguard_count" -ge (\d+)', text)
        self.assertIsNotNone(condition, "fork-guard.sh 缺少 forkguard 行为名下限条件")
        floor = int(condition.group(1))
        self.assertEqual(
            floor,
            REGISTERED_FLOOR,
            f"-ge 条件的下限({floor})必须等于登记下限({REGISTERED_FLOOR});"
            "只改消息不改条件的回归曾让删除行为名仍然绿灯",
        )
        messages = re.findall(r"至少保留 (\d+) 条独立 forkguard", text)
        self.assertTrue(messages, "缺少下限成功消息")
        for number in messages:
            self.assertEqual(
                int(number),
                floor,
                f"消息中的下限({number})与 -ge 条件({floor})不一致",
            )
        failure = re.search(r"登记下限为 (\d+)", text)
        self.assertIsNotNone(failure, "缺少下限失败消息")
        self.assertEqual(int(failure.group(1)), floor, "失败消息的下限与条件不一致")


class ForkGuardRegisterRowsTest(unittest.TestCase):
    @staticmethod
    def _register_rows(text):
        """fingerprints=( … ) 数组内的登记行（theme|desc|file|pat）。"""
        match = re.search(r"^fingerprints=\(\n(.*?)^\)$", text, re.S | re.M)
        if match is None:
            return None
        rows = []
        for line in match.group(1).splitlines():
            stripped = line.strip()
            if not stripped or not stripped.endswith('"') or not stripped.startswith('"'):
                continue
            fields = stripped.strip('"').split("|")
            rows.append(fields)
        return rows

    def test_register_rows_are_well_formed_and_unique(self):
        # round-9 评审（突变幸存者 m-A）：fbfbf90029 的去重——每个针
        # （file|pat）恰好登记一次——没有钉。指纹层只对「针消失」红，对
        # 重复登记永远绿：合并/冲突解决悄悄重新引入字节等值重复行（或
        # 上轮删除的 () 孪生行）时，全绿照旧。本钉把「每行 3 个 | 的
        # 良构形状」与「file+pat 唯一」一起钉死。
        text = FORK_GUARD.read_text(encoding="utf-8")
        rows = self._register_rows(text)
        self.assertIsNotNone(rows, "fork-guard.sh 缺少 fingerprints=( 数组")
        self.assertTrue(rows, "fingerprints=( 数组为空")
        seen = {}
        for fields in rows:
            self.assertEqual(
                len(fields), 4,
                f"登记行必须是 theme|desc|file|pat（3 个 |），得到 {len(fields)} 个字段: {fields}",
            )
            key = (fields[2], fields[3])
            self.assertNotIn(
                key, seen,
                f"登记针重复: {key}（重复登记会让指纹层对同一行为红两次、"
                "并对删除行的去重回归全绿）",
            )
            seen[key] = True


if __name__ == "__main__":
    unittest.main()
