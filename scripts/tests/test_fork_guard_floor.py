"""fork-guard.sh 下限的一致性守卫。

钉死:每个下限的条件、成功消息、失败消息三处必须是同一个数字
(评审 #484 round-3 B2 的教训——只改消息字符串不改 `-ge` 条件的回归
让删行为名仍然绿灯)。历史备注:该测试曾随 96 下限的废弃谱系撰写;
rebase 到 #721 后的 main 起,登记下限按 main 的 64 执行(round-47 B1:
钉值未随"随 main 骑行"同步,是当时唯一让 CI 常红的自红测试)。

Round-9 (#963):守卫增加了第二个下限——指纹数组自身的总数下限(CI 运行
仓内这份脚本,没有总数下限时批量删锚点仍然全绿)。两层下限各自钉死
三元组(条件/成功/失败),失败消息的短语刻意互相区别(「低于登记下限」
vs「登记下限为」),让逐条配对无歧义。
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FORK_GUARD = ROOT / "scripts" / "fork-guard.sh"

# 当前登记下限(main @ c08c8c022 起 docs/fork-modifications.md 登记为 64;
# 随 fork 登记同步推进)。
REGISTERED_FLOOR = 64

# 指纹层登记下限(#963 round-9 起,round-10 随 10 条新锚点推进到 364;与
# fork-guard.sh 的字面量同步推进,docs/fork-modifications.md round-10 节
# 登记为 364)。
REGISTERED_FINGERPRINT_FLOOR = 364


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
        self.assertEqual(
            floor,
            registered_floor,
            f"{label}-ge 条件的下限({floor})必须等于登记下限({registered_floor});"
            "只改消息不改条件的回归曾让删除行为名仍然绿灯",
        )
        messages = re.findall(success_pattern, text)
        self.assertTrue(messages, f"缺少{label}下限成功消息")
        for number in messages:
            self.assertEqual(
                int(number),
                floor,
                f"{label}消息中的下限({number})与 -ge 条件({floor})不一致",
            )
        failure = re.search(failure_pattern, text)
        self.assertIsNotNone(failure, f"缺少{label}下限失败消息")
        self.assertEqual(
            int(failure.group(1)),
            floor,
            f"{label}失败消息的下限与条件不一致",
        )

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
            # 短语刻意区别于 forkguard 层:两层的失败消息不能互相匹配。
            r"低于登记下限 (\d+)",
            REGISTERED_FINGERPRINT_FLOOR,
            "指纹层",
        )


if __name__ == "__main__":
    unittest.main()
