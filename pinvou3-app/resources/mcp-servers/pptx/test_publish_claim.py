# -*- coding: utf-8 -*-
"""_publish_claim 硬链接回退路径的 no-overwrite 语义(审阅 P2 @4e829551d)。

不支持硬链接的文件系统上 os.link 以 EPERM(而非 EEXIST)失败,旧代码把一切
OSError 都当作「文件系统不支持链接」直接 os.replace,把已探测名上的既有
成品一并覆盖——同标题的第二次导出静默毁掉第一次。修复后回退路径先显式
探测存在性,被占(含悬空符号链接)就换 _safe_join 序列的下一个空位。

跑法: python test_publish_claim.py
全过 → 退出码 0;有失败 → 打印 [FAIL] 明细并退出码 1。
"""
import errno
import os
import sys
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, _HERE)

# 与 server.py 的读取时机对齐:先指会话产物目录再导入。
_TMP = tempfile.mkdtemp(prefix="pptx_publish_test_")
os.environ.setdefault("PINVOU3_SESSION_ARTIFACTS", _TMP)

import server  # noqa: E402


def _fail(name, detail):
    print("[FAIL] %s: %s" % (name, detail))
    sys.exit(1)


def _patched_link_raise_eperm(src, dst):
    raise OSError(errno.EPERM, "operation not permitted")


def test_fallback_preserves_earlier_same_name_export():
    directory = tempfile.mkdtemp(prefix="pptx_claim_", dir=_TMP)
    first = os.path.join(directory, "演示文稿.pptx")
    with open(first, "w", encoding="utf-8") as f:
        f.write("first deck")
    pending = os.path.join(_TMP, "pending-second.pptx")
    with open(pending, "w", encoding="utf-8") as f:
        f.write("second deck")

    original_link = os.link
    os.link = _patched_link_raise_eperm
    try:
        out = server._publish_claim(pending, directory, "演示文稿", ".pptx")
    finally:
        os.link = original_link

    expected = os.path.join(directory, "演示文稿(1).pptx")
    if out != expected:
        _fail("no-overwrite", "expected %s, got %s" % (expected, out))
    with open(first, "r", encoding="utf-8") as f:
        if f.read() != "first deck":
            _fail("no-overwrite", "the earlier same-name export was clobbered")
    with open(out, "r", encoding="utf-8") as f:
        if f.read() != "second deck":
            _fail("no-overwrite", "the new export did not land at the next suffix")
    if os.path.exists(pending):
        _fail("no-overwrite", "the staged pending file should have been consumed")


def test_fallback_still_publishes_to_a_free_name():
    directory = tempfile.mkdtemp(prefix="pptx_claim_free_", dir=_TMP)
    pending = os.path.join(_TMP, "pending-fresh.pptx")
    with open(pending, "w", encoding="utf-8") as f:
        f.write("fresh deck")

    original_link = os.link
    os.link = _patched_link_raise_eperm
    try:
        out = server._publish_claim(pending, directory, "演示文稿", ".pptx")
    finally:
        os.link = original_link

    if out != os.path.join(directory, "演示文稿.pptx"):
        _fail("availability", "a free name must still take the base name, got %s" % out)
    with open(out, "r", encoding="utf-8") as f:
        if f.read() != "fresh deck":
            _fail("availability", "the published content does not match the staged pending file")


def test_real_hardlink_claim_works_when_supported():
    directory = tempfile.mkdtemp(prefix="pptx_claim_real_", dir=_TMP)
    probe_a = os.path.join(_TMP, "probe-a")
    probe_b = os.path.join(_TMP, "probe-b")
    with open(probe_a, "w") as f:
        f.write("probe")
    try:
        os.link(probe_a, probe_b)
    except OSError:
        os.remove(probe_a)
        print("SKIP: hard links unavailable on this filesystem; real-claim arm skipped")
        return
    os.remove(probe_a)
    os.remove(probe_b)

    pending = os.path.join(_TMP, "pending-real.pptx")
    with open(pending, "w", encoding="utf-8") as f:
        f.write("real deck")
    out = server._publish_claim(pending, directory, "演示文稿", ".pptx")
    if out != os.path.join(directory, "演示文稿.pptx"):
        _fail("atomic-claim", "expected the base name on a hard-link filesystem, got %s" % out)
    with open(out, "r", encoding="utf-8") as f:
        if f.read() != "real deck":
            _fail("atomic-claim", "published content mismatch")


if __name__ == "__main__":
    test_fallback_preserves_earlier_same_name_export()
    test_fallback_still_publishes_to_a_free_name()
    test_real_hardlink_claim_works_when_supported()
    print("ok: 3 arms passed")
