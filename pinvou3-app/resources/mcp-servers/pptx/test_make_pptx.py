# -*- coding: utf-8 -*-
"""
pptx 工具(make_pptx)测试用例 —— 覆盖主题、版式、缩略图、schema 钉与会话产物暂存发布加固。

跑法(用自带 python-pptx 的解释器):
    python -B test_make_pptx.py
全过 → 退出码 0;有失败 → 打印 [FAIL] 明细并退出码 1。pytest 亦可直接收集执行。

覆盖范围:
  1. 主题名中→英归一(_resolve_theme):中文/英文/大小写/长串/未知兜底
  2. make_pptx 基本:生成合法 .pptx、可被 python-pptx 打开、页数对
  3. 落盘位置与产物暂存/发布:会话产物目录(PINVOU3_SESSION_ARTIFACTS 或旗标覆盖)、
     隐藏 stage、无覆盖原子占位(含无硬链接文件系统回退)、重定向/符号链接守卫、启动清扫
  4. 9 套主题全部能渲染
  5. 封面缩略图:注入真封面或剥离纯白占位
  6. 10 种 layout 全渲染
  7. slides JSON 字符串兼容 / 8. 调试文件回归 / 9. MCP stdio 协议与子进程会话目录
  10–17. JSON 抢救、per-layout anyOf schema、explicit-null、falsy 值、坏元素过滤、缩略图剥离

环境隔离:导入模块不修改 os.environ;每个 @case 在临时子目录设置
PINVOU3_SESSION_ARTIFACTS 并在结束时恢复原环境变量与全局状态。
"""
import atexit
import errno
import functools
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace
from unittest.mock import patch

_HERE = os.path.dirname(os.path.abspath(__file__))
_SERVER_PATH = os.path.join(_HERE, "server.py")
_MODULE_NAME = "pinvou_pptx_server_test"

# 仅保留一个临时根路径供断言引用;不改动 PINVOU3_SESSION_ARTIFACTS。
_TMP = tempfile.mkdtemp(prefix="pptx_test_")
atexit.register(shutil.rmtree, _TMP, ignore_errors=True)
ENOTSUP = getattr(errno, "ENOTSUP", getattr(errno, "EOPNOTSUPP", 45))


def _load_server_module():
    spec = importlib.util.spec_from_file_location(_MODULE_NAME, _SERVER_PATH)
    module = importlib.util.module_from_spec(spec)
    sys.modules[_MODULE_NAME] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop(_MODULE_NAME, None)
        raise
    return module


try:
    server = _load_server_module()
    from pptx import Presentation
except ImportError as exc:
    # 缺依赖宿主的干净跳过:pytest 收集中(pytest 已在 sys.modules)用模块级 skip
    # 让 pytest 报 skip;原生 runner 则打印 [SKIP] 行后以 0 退出 —— 缺可选依赖
    # 绝不能变成失败退出码或 traceback。
    if "pytest" in sys.modules:
        import pytest
        pytest.skip("pptx server dependencies unavailable: %s" % exc,
                    allow_module_level=True)
    print("[SKIP] pptx server dependencies unavailable: %s" % exc)
    sys.exit(0)


from contextlib import contextmanager  # noqa: E402

_RESULTS = []


@contextmanager
def _isolated_env():
    had_env = "PINVOU3_SESSION_ARTIFACTS" in os.environ
    old_env = os.environ.get("PINVOU3_SESSION_ARTIFACTS")
    old_session_dir = server._session_artifacts_dir
    with tempfile.TemporaryDirectory(prefix="case_", dir=_TMP) as case_dir:
        os.environ["PINVOU3_SESSION_ARTIFACTS"] = case_dir
        server._session_artifacts_dir = None
        try:
            yield case_dir
        finally:
            server._session_artifacts_dir = old_session_dir
            if had_env:
                os.environ["PINVOU3_SESSION_ARTIFACTS"] = old_env
            else:
                os.environ.pop("PINVOU3_SESSION_ARTIFACTS", None)


@contextmanager
def _assert_raises(exc_type):
    try:
        yield
    except exc_type:
        return
    else:
        raise AssertionError("expected %r to be raised" % (exc_type,))


def case(name):
    def deco(fn):
        @functools.wraps(fn)
        def run():
            try:
                with _isolated_env():
                    fn()
            except AssertionError as e:
                _RESULTS.append((name, False, str(e)))
                print("[FAIL] %s -> %s" % (name, e))
                # 自带 runner 只记录不抛出;pytest 执行时 PYTEST_CURRENT_TEST 存在,
                # 重新抛出使 pytest 同样判失败,两个运行器都不会假绿。
                if os.environ.get("PYTEST_CURRENT_TEST"):
                    raise
            except Exception as e:
                _RESULTS.append((name, False, "异常: %s" % e))
                print("[FAIL] %s -> 异常: %s" % (name, e))
                if os.environ.get("PYTEST_CURRENT_TEST"):
                    raise
            else:
                _RESULTS.append((name, True, ""))
                print("[PASS] %s" % name)
        run._is_case = True
        return run
    return deco


def _deck(*slides):
    return list(slides)


# ── 1. 主题名归一 ────────────────────────────────────────────────────────
@case("1. 主题名中→英归一 _resolve_theme")
def test_resolve_theme():
    cases = {
        "business-blue": "business-blue",
        "商务蓝": "business-blue",
        "商务": "business-blue",
        "科技": "tech-dark",
        "TECH-DARK": "tech-dark",          # 大小写容错
        "政务红": "gov-red",
        "创意紫色风格": "creative-purple",  # 长串包含匹配
        "金融年报": "navy-gold",
        "极简": "minimal-mono",
        "午夜蓝": "midnight",
        "深蓝": "midnight",                # 精确别名优先于「蓝」
        "green": "fresh-green",
        "xyz不存在": "business-blue",       # 未知兜底默认
        "": "business-blue",
        None: "business-blue",
    }
    for inp, want in cases.items():
        got = server._resolve_theme(inp)
        assert got == want, "_resolve_theme(%r) = %r,期望 %r" % (inp, got, want)
    # 9 套主题的 key 都应能被自身解析
    for key in server.THEMES:
        assert server._resolve_theme(key) == key, "主题 key %r 应原样解析" % key


# ── 2. 基本生成 + 合法性 ─────────────────────────────────────────────────
@case("2. make_pptx 生成合法 .pptx、页数对")
def test_make_pptx_basic():
    deck = _deck(
        {"layout": "cover", "title": "测试报告", "subtitle": "子标题", "date": "2026-06-22"},
        {"layout": "bullets", "title": "要点", "bullets": ["第一点", "第二点", "第三点"]},
    )
    r = server.make_pptx(theme="business-blue", slides=deck, filename="test_basic")
    assert r.get("ok") is True, "返回应 ok=True,实际 %r" % r
    assert os.path.isfile(r["path"]), "产物文件应存在: %s" % r["path"]
    assert r["slides"] == 2, "页数应为 2,实际 %r" % r["slides"]
    prs = Presentation(r["path"])  # 能打开 = 合法 pptx
    assert len(prs.slides) == 2, "python-pptx 读到的页数应为 2,实际 %d" % len(prs.slides)


# ── 3. 落盘位置(回归本次修复:绝不写 getcwd/app 目录)──────────────────
@case("3. 落盘进会话产物目录,不写进程当前目录")
def test_output_location():
    r = server.make_pptx(theme="business-blue",
                         slides=[{"layout": "cover", "title": "位置测试"}],
                         filename="test_loc")
    p = os.path.abspath(r["path"])
    assert p.startswith(os.path.abspath(_TMP)), "应落在产物目录 %s 下,实际 %s" % (_TMP, p)
    cwd = os.path.abspath(os.getcwd())
    assert not p.startswith(cwd) or _TMP.startswith(cwd), "不应落进进程当前目录: %s" % p
    assert "target" not in p and "Program Files" not in p, "不应落进构建/安装目录: %s" % p


@case("会话模式: 已配置的产物目录不可用时报告失败")
def test_configured_output_directory_unavailable():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        blocked = os.path.join(root, "artifacts")
        with open(blocked, "w", encoding="utf-8") as f:
            f.write("already a file")
        with patch.object(server, "_session_artifacts_dir", blocked):
            result = server.make_pptx(slides=[{"layout": "cover", "title": "位置测试"}])
        assert result.get("ok") is False, result
        assert "产物目录" in result.get("error", ""), result
        assert "无法创建" in result.get("error", ""), result
        assert blocked not in result.get("error", ""), "错误信息不得泄露配置路径"
        assert os.listdir(root) == ["artifacts"], "不得改写到会话之外"


@case("会话模式: 相对路径产物目录被拒绝且不写 cwd")
def test_relative_configured_directory_is_rejected():
    with tempfile.TemporaryDirectory(dir=_TMP) as scratch:
        cwd = os.getcwd()
        os.chdir(scratch)
        try:
            with patch.object(server, "_session_artifacts_dir", os.path.join("rel", "sess", "artifacts")):
                result = server.make_pptx(slides=[{"layout": "cover", "title": "相对路径"}])
        finally:
            os.chdir(cwd)
        assert result.get("ok") is False, result
        assert "产物目录" in result.get("error", ""), result
        # 相对路径拒绝必须带回「路径无效」专属文案。
        assert "无效" in result.get("error", ""), result
        assert "rel" not in result.get("error", ""), "错误信息不得泄露配置路径"
        assert os.listdir(scratch) == [], "相对路径配置不得在进程当前目录建目录或落盘"


@case("会话模式: 产物发布后清理失败仍报成功")
def test_stage_cleanup_failure_after_publish_still_reports_success():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        destination = os.path.join(root, "sessions", "controlled-session", "artifacts")
        real_tempdir = tempfile.TemporaryDirectory

        class FlakyCleanup(real_tempdir):
            def __exit__(self, *args):
                raise OSError("fixture cleanup failure")

        def render_ok(_spec, path):
            with open(path, "wb") as f:
                f.write(b"not a real package, publish-path only")

        with patch.object(server, "tempfile", SimpleNamespace(TemporaryDirectory=FlakyCleanup)):
            with patch.object(server, "_session_artifacts_dir", destination):
                with patch.object(server, "render", side_effect=render_ok):
                    result = server.make_pptx(slides=[{"layout": "cover", "title": "清理失败"}])
        assert result.get("ok") is True, result
        assert os.path.isfile(result["path"]), result


@case("会话模式: 半成品渲染失败不发布且清理 stage")
def test_partial_scoped_output_is_not_published():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        destination = os.path.join(root, "sessions", "controlled-session", "artifacts")
        deck = [{"layout": "cover", "title": "位置测试"}]

        seen_paths = []

        def render_then_fail(_spec, path):
            seen_paths.append(path)
            with open(path, "wb") as f:
                f.write(b"incomplete PPT package")
            raise OSError("fixture write failure after partial output")

        with patch.object(server, "_session_artifacts_dir", destination):
            with patch.object(server, "render", side_effect=render_then_fail):
                failed = server.make_pptx(slides=deck, filename="result")
            assert not failed["ok"] and os.listdir(destination) == [], failed
            # 错误文案钉住真实抛出的 fixture 异常:若 `if not published: raise`
            # 的守卫被改成 pass,这里会拿到 UnboundLocalError 文案而非原文。
            assert "fixture write failure after partial output" in failed.get("error", ""), failed
            recovered = server.make_pptx(slides=deck, filename="result")
        # 断言放到 make_pptx 之外:渲染侧 effect 里抛 AssertionError 会被
        # make_pptx 的 broad except 吞掉,导致隐藏前缀实际上没有被钉住。
        assert seen_paths, "render side effect must have run"
        stage_rel = os.path.relpath(os.path.dirname(seen_paths[0]), destination)
        assert stage_rel.startswith(".pptx-") and os.sep not in stage_rel, stage_rel
        assert recovered["ok"], recovered
        assert os.listdir(destination) == ["result.pptx"]
        assert len(Presentation(recovered["path"]).slides) == 1


def _directory_redirect(path, target):
    if os.name == "nt":
        # A directory junction exercises the reparse-point check without
        # requiring the Windows symbolic-link privilege on the test runner.
        import _winapi

        _winapi.CreateJunction(target, path)
    else:
        os.symlink(target, path, target_is_directory=True)


def _dangling_link(path, target):
    # nt uses a directory junction (target may not exist and no symlink privilege
    # is needed); other platforms use a plain symbolic link.
    if os.name == "nt":
        import _winapi

        _winapi.CreateJunction(target, path)
    else:
        os.symlink(target, path)


@case("会话模式: 拒绝重定向的会话目录")
def test_redirected_session_directory_is_rejected():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "other-session")
        session = os.path.join(root, "sessions", "controlled-session")
        os.mkdir(target)
        os.makedirs(os.path.dirname(session))
        _directory_redirect(session, target)
        destination = os.path.join(session, "artifacts")
        with patch.object(server, "_session_artifacts_dir", destination):
            result = server.make_pptx(slides=[{"layout": "cover", "title": "会话目录"}])
        assert result.get("ok") is False and "产物目录" in result.get("error", ""), result
        # 重定向拒绝必须带回重定向专属文案(不再折叠成笼统的「无法创建」)。
        assert "重定向" in result.get("error", ""), result
        assert destination not in result.get("error", ""), "错误信息不得泄露配置路径"
        assert os.listdir(target) == [], "不得在重定向目标下创建产物目录"


@case("会话模式: 拒绝重定向的产物目录")
def test_redirected_artifact_directory_is_rejected():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "other-artifacts")
        session = os.path.join(root, "sessions", "controlled-session")
        os.mkdir(target)
        os.makedirs(session)
        destination = os.path.join(session, "artifacts")
        _directory_redirect(destination, target)
        with patch.object(server, "_session_artifacts_dir", destination):
            result = server.make_pptx(slides=[{"layout": "cover", "title": "产物目录"}])
        assert result.get("ok") is False and "产物目录" in result.get("error", ""), result
        # 重定向拒绝必须带回重定向专属文案。
        assert "重定向" in result.get("error", ""), result
        assert destination not in result.get("error", ""), "错误信息不得泄露配置路径"
        assert os.listdir(target) == [], "不得写入重定向的产物目录"


@case("会话模式: 允许重定位会话根目录之上的祖先")
def test_relocated_sessions_root_is_supported():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "relocated-sessions")
        sessions = os.path.join(root, "sessions")
        os.mkdir(target)
        _directory_redirect(sessions, target)
        destination = os.path.join(sessions, "controlled-session", "artifacts")
        with patch.object(server, "_session_artifacts_dir", destination):
            result = server.make_pptx(
                slides=[{"layout": "cover", "title": "会话根目录"}],
                filename="relocated",
            )
        assert result.get("ok") is True, result
        assert result["path"] == os.path.join(destination, "relocated.pptx"), result
        stored = os.path.join(target, "controlled-session", "artifacts", "relocated.pptx")
        assert len(Presentation(stored).slides) == 1


@case("会话模式: office 锁文件名加前缀保证可见")
def test_session_lock_filename_is_prefixed():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        destination = os.path.join(root, "sessions", "controlled-session", "artifacts")
        with patch.object(server, "_session_artifacts_dir", destination):
            result = server.make_pptx(
                slides=[{"layout": "cover", "title": "锁文件名"}],
                filename="~$final",
            )
        assert result.get("ok") is True, result
        # 会话清单跳过 ~$ 锁文件;不加前缀产物会写成功却对用户不可见。
        assert os.path.basename(result["path"]) == "PPT-~$final.pptx", result
        assert os.listdir(destination) == ["PPT-~$final.pptx"]


@case("会话模式: 悬空符号链接占用名取后缀不穿透")
def test_dangling_symlink_collision_takes_suffix():
    # 撞名占位必须识别悬空链接本体(_publish_claim 的 os.link EEXIST 原子占位)
    # 并取下一个空位后缀,链接与链接目标都保持原样。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        outside = os.path.join(root, "outside")
        os.mkdir(outside)
        destination = os.path.join(root, "sessions", "controlled-session", "artifacts")
        os.makedirs(destination)
        _dangling_link(
            os.path.join(destination, "result.pptx"),
            os.path.join(outside, "payload.txt"),
        )
        with patch.object(server, "_session_artifacts_dir", destination):
            result = server.make_pptx(
                slides=[{"layout": "cover", "title": "悬空链接"}],
                filename="result",
            )
        assert result.get("ok") is True, result
        assert os.path.basename(result["path"]) == "result(1).pptx", result
        assert os.path.lexists(os.path.join(destination, "result.pptx")), "悬空链接应保持原样"
        assert not os.path.exists(os.path.join(outside, "payload.txt")), "不得跟随悬空链接把产物写到目录外"


@case("启动清扫: 回收超龄 stage 目录")
def test_stale_stage_dir_sweep():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        stale = os.path.join(root, ".pptx-stale")
        fresh = os.path.join(root, ".pptx-fresh")
        other_old = os.path.join(root, "other-old")
        keep = os.path.join(root, ".pptx-file")
        for d in (stale, fresh, other_old):
            os.mkdir(d)
        old = time.time() - 2 * 3600
        for path in (stale, other_old):
            os.utime(path, (old, old))
        with open(keep, "wb") as f:
            f.write(b"deck")
        os.utime(keep, (old, old))
        server._sweep_stale_stage_dirs(root, now=time.time())
        assert not os.path.exists(stale), "超龄 stage 目录应被回收"
        assert os.path.isdir(fresh), "新鲜 stage 目录不得被误删"
        assert os.path.isdir(other_old), "非 stage 前缀的超龄目录不得被删除"
        assert os.path.isfile(keep), "同名前缀的普通文件不得被当目录清理"


@case("会话模式: 尾随分隔符不绕过产物目录重定向守卫")
def test_trailing_separator_artifact_directory_is_rejected():
    # 回归钉:os.lstat 对「path/」「path/.」会解析(跟随)末组件,dirname 又会
    # 剥掉尾随分隔符 —— 不先做词法归一,符号链接重定向可借尾随分隔符绕过
    # 守卫,产物被写进重定向目标。
    for suffix in ("/", "/.", "/./", "//"):
        with tempfile.TemporaryDirectory(dir=_TMP) as root:
            target = os.path.join(root, "outside")
            destination = os.path.join(root, "sessions", "controlled-session", "artifacts")
            os.mkdir(target)
            os.makedirs(os.path.dirname(destination))
            _directory_redirect(destination, target)
            with patch.object(server, "_session_artifacts_dir", destination + suffix):
                result = server.make_pptx(slides=[{"layout": "cover", "title": "尾随分隔符"}])
            assert result.get("ok") is False and "产物目录" in result.get("error", ""), \
                (suffix, result)
            assert "重定向" in result.get("error", ""), (suffix, result)
            assert os.listdir(target) == [], "尾随分隔符不得绕过重定向守卫: %r" % suffix


@case("会话模式: 尾随分隔符不绕过会话目录重定向守卫")
def test_trailing_separator_session_directory_is_rejected():
    # dirname 会剥掉尾随分隔符:带尾斜杠的会话目录让 dirname 指向产物目录
    # 本身,父级(符号链接的会话目录)从未被 lstat 检查 —— 归一后必须原样拒绝。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "other-session")
        session = os.path.join(root, "sessions", "controlled-session")
        os.mkdir(target)
        os.makedirs(os.path.dirname(session))
        _directory_redirect(session, target)
        destination = os.path.join(session, "artifacts") + "/"
        with patch.object(server, "_session_artifacts_dir", destination):
            result = server.make_pptx(slides=[{"layout": "cover", "title": "会话目录"}])
        assert result.get("ok") is False and "产物目录" in result.get("error", ""), result
        assert "重定向" in result.get("error", ""), result
        assert os.listdir(target) == [], "尾随分隔符不得绕过会话目录守卫"


@case("会话模式: 文件系统根目录被判无效(in-process 类别钉)")
def test_filesystem_root_session_dir_is_invalid_in_process():
    # 发布守卫钉:文件系统根("/",posix 上词法归一后仍保留的 "//")必须被判
    # _SessionArtifactsInvalidError —— 守卫在 makedirs 之前词法拒绝(session ==
    # directory)。删除该守卫的变异下,原 56/56 全绿(缺口),本测试变红。
    for root in ("/", "//"):
        try:
            server._prepare_session_artifacts_dir(root)
        except server._SessionArtifactsInvalidError as exc:
            # 类别 + 消息文案都要钉住:折叠成 Redirect/笼统创建失败都算回归。
            assert "Invalid session output directory" in str(exc), (root, str(exc))
        else:
            raise AssertionError(
                "expected _SessionArtifactsInvalidError for filesystem root %r" % root
            )


@case("启动清扫: 跳过符号链接或相对路径根")
def test_sweep_does_not_follow_symlinked_root():
    # 启动清扫必须在根验证之后:符号链接的产物根会让扫描落进本会话并不拥有
    # 的真实目录(链接 TARGET),把别人的 stage 残留当成自己的删掉;相对路径
    # 根依赖未经守卫的启动 cwd,同样不得清扫。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "outside")
        os.mkdir(target)
        stale = os.path.join(target, ".pptx-stale")
        os.mkdir(stale)
        old = time.time() - 2 * 3600
        os.utime(stale, (old, old))
        link = os.path.join(root, "artifacts")
        _directory_redirect(link, target)
        server._sweep_stale_stage_dirs(link, now=time.time())
        assert os.path.isdir(stale), "符号链接产物根不得被穿透清扫"
        assert os.path.isdir(link), "符号链接本体不得被改动"
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        os.makedirs(os.path.join(root, "nested"))
        stale = os.path.join(root, "nested", "rel-artifacts", ".pptx-stale")
        os.makedirs(stale)
        os.utime(stale, (old, old))
        cwd = os.getcwd()
        os.chdir(root)
        try:
            server._sweep_stale_stage_dirs(os.path.join("nested", "rel-artifacts"), now=time.time())
        finally:
            os.chdir(cwd)
        assert os.path.isdir(stale), "相对路径产物根不得被启动清扫"


@case("启动清扫: 文件系统根整体跳过,不触碰 os.scandir")
def test_sweep_skips_filesystem_root_without_scanning():
    # 对称钉:发布守卫拒绝文件系统根,启动清扫也必须整体跳过 —— 否则
    # PINVOU3_SESSION_ARTIFACTS=/ 会通过清扫验证、扫描(乃至删除)根下的
    # stage 目录。os.scandir 一旦被调用即失败:短路必须发生在扫描之前。
    def _forbidden_scandir(*args, **kwargs):
        raise AssertionError("filesystem root must short-circuit before os.scandir")

    with patch.object(os, "scandir", side_effect=_forbidden_scandir):
        server._sweep_stale_stage_dirs("/", now=time.time())


@case("启动清扫: junction/reparse 点条目跳过不删穿,符号链接条目不删除")
def test_sweep_skips_reparse_points_and_symlink_entries():
    # 变异钉(镜像 fs-root 钉的 mock 模式):Windows junction 不是符号链接
    # (3.8 起 os.path.islink 对 junction 返回 False),rmtree 只拒绝 symlink,
    # 会直接删穿 junction 的 TARGET —— 删除前必须用发布守卫同一 reparse-bit
    # 判据跳过。三个假 DirEntry 一轮扫描分别钉住:
    #   (a) reparse 点 stage 条目 → rmtree 不得被调用(删掉 reparse 检查 → 红);
    #   (b) 无 reparse 位的同型对照条目 → rmtree 恰好一次(对照防止过度跳过);
    #   (c) 符号链接形状条目(is_dir(follow_symlinks=False)=False)→ 不删除
    #       (删掉 follow_symlinks=False kwarg → 假条目的 is_dir 在跟随语义下
    #       返回 True → rmtree 被调用 → 红,钉住 kwarg 确实传入)。
    class _FakeStageEntry:
        def __init__(self, name, path, *, is_dir_lstat, is_symlink, reparse):
            self.name = name
            self.path = path
            self._is_dir_lstat = is_dir_lstat
            # 跟随语义视图:符号链接指向目录时 is_dir() 为 True(正是 kwarg
            # 缺失变异会走的分支)。
            self._is_dir_followed = is_dir_lstat or is_symlink
            self._st = SimpleNamespace(
                st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT if reparse else 0,
                st_mtime=time.time() - 2 * 3600,  # 超龄,让删除判定只取决于 reparse/类型
                st_mode=stat.S_IFDIR | 0o755,
            )

        def is_dir(self, follow_symlinks=True):
            return self._is_dir_followed if follow_symlinks else self._is_dir_lstat

        def stat(self, follow_symlinks=True):
            return self._st  # DirEntry 缓存 lstat:两种语义都返回同一份

    removed = []

    def recording_rmtree(path, *args, **kwargs):
        removed.append(path)

    entries = [
        _FakeStageEntry(".pptx-junction", "/fake/.pptx-junction",
                        is_dir_lstat=True, is_symlink=False, reparse=True),
        _FakeStageEntry(".pptx-real-old", "/fake/.pptx-real-old",
                        is_dir_lstat=True, is_symlink=False, reparse=False),
        _FakeStageEntry(".pptx-symlink", "/fake/.pptx-symlink",
                        is_dir_lstat=False, is_symlink=True, reparse=False),
    ]
    junction, real_old, symlink = entries
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        with patch.object(os, "scandir", return_value=iter(entries)):
            with patch.object(shutil, "rmtree", side_effect=recording_rmtree):
                server._sweep_stale_stage_dirs(root, now=time.time())
    # (a) junction/reparse 点条目:不得删除(更不得删穿 TARGET)。
    assert junction.path not in removed, removed
    # (b) 对照:同型但无 reparse 位的超龄 stage 目录恰好被回收一次。
    assert removed.count(real_old.path) == 1, removed
    # (c) 符号链接形状条目:lstat 视图不是目录,不得进入删除分支。
    assert symlink.path not in removed, removed


@case("发布占位: 可见名被占时取后缀不覆盖已有产物")
def test_publish_claim_takes_next_free_name():
    # 撞名发布的原子占位:可见名已被占用(含并发进程抢先)时不得覆盖,必须
    # 按 _publish_claim 的同一后缀序列落到下一个空位。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        existing = os.path.join(root, "result.pptx")
        with open(existing, "wb") as f:
            f.write(b"previous artifact")
        pending = os.path.join(root, ".pptx-stage-pending")
        with open(pending, "wb") as f:
            f.write(b"new artifact")
        out = server._publish_claim(pending, root, "result", ".pptx")
        assert os.path.basename(out) == "result(1).pptx", out
        with open(existing, "rb") as f:
            assert f.read() == b"previous artifact", "已发布产物不得被覆盖"


@case("发布占位: 候选后缀步进有界,到顶优雅失败(make_pptx 转错误 dict)")
def test_publish_claim_suffix_stepping_is_bounded():
    # 对抗性占用上限钉。两个变异面:
    #   - 删除 _PUBLISH_CLAIM_MAX_SUFFIX_STEPS 常量 → patch.object(下方)抛
    #     AttributeError 立即红;
    #   - 只删循环内的到顶检查 → 本测试按构造挂死(os.link 永远 EEXIST、循环
    #     无界),挂死无法在套件内变红 —— 常量存在性断言是变异可见性的兜底,
    #     运行时防护靠 native runner 的 timeout 判红。
    assert hasattr(server, "_PUBLISH_CLAIM_MAX_SUFFIX_STEPS"), \
        "bounded-step 常量被删除:无界步进变异会让下面的测试挂死而非变红"
    calls = []

    def counting_link(src, dst, *args, **kwargs):
        calls.append(dst)
        raise FileExistsError(errno.EEXIST, "occupied")

    with patch.object(server, "_PUBLISH_CLAIM_MAX_SUFFIX_STEPS", 50):
        with patch.object(os, "link", side_effect=counting_link):
            with patch.object(os.path, "lexists", return_value=True):
                # 上限边界:恰好尝试 50 个候选(n=0..49)后到顶抛错,不空转。
                try:
                    server._publish_claim("pending", "unused-dir", "result", ".pptx")
                except OSError as exc:
                    assert "no free artifact name after 50 candidates" in str(exc), exc
                else:
                    raise AssertionError("expected the bounded-step OSError")
        assert len(calls) == 50, len(calls)
        # make_pptx 已把该 OSError 转成错误 dict(优雅失败,不炸 handler、不留可见产物)。
        with patch.object(os, "link", side_effect=counting_link):
            with patch.object(os.path, "lexists", return_value=True):
                with tempfile.TemporaryDirectory(dir=_TMP) as art:
                    with patch.object(server, "_session_artifacts_dir", art):
                        result = server.make_pptx(
                            slides=[{"layout": "cover", "title": "上限钉"}],
                            filename="capped",
                        )
                    assert result.get("ok") is False, result
                    assert "no free artifact name" in result.get("error", ""), result
                    assert os.listdir(art) == [], os.listdir(art)


# ── 4. 9 套主题全渲染 ────────────────────────────────────────────────────
@case("4. 9 套主题全部能渲染")
def test_all_themes():
    deck = [{"layout": "cover", "title": "主题测试"},
            {"layout": "kpi", "title": "数据", "items": [{"num": "99%", "label": "满意度"}]}]
    for i, theme in enumerate(server.THEMES):
        r = server.make_pptx(theme=theme, slides=deck, filename="test_theme_%d" % i)
        assert r.get("ok") is True, "主题 %s 渲染失败: %r" % (theme, r)
        assert r.get("theme") == theme, "主题应为 %s,实际 %r" % (theme, r.get("theme"))


# ── 5. 封面缩略图(产物卡封面靠它)────────────────────────────────────
# 画得出真封面 → 注入且不得是 python-pptx 默认模板那张纯白占位图
# (占位图曾让产物卡渲染出一大块空白封面);画不出 → 剥离占位图,
# 包里必须没有 docProps/thumbnail.jpeg(前端读不到即回退紧凑图标态)。
def _template_placeholder_bytes():
    """python-pptx 默认模板自带的纯白占位缩略图 bytes(256x192 全白)。"""
    import pptx
    tpl = os.path.join(os.path.dirname(pptx.__file__), "templates", "default.pptx")
    with zipfile.ZipFile(tpl) as z:
        return z.read("docProps/thumbnail.jpeg")


def _thumbnail_uniform_colors(jpeg_bytes, cap=256):
    """缩略图去重后的颜色数(封顶 cap;返回 None = PIL 解不开)。"""
    try:
        from PIL import Image
        from io import BytesIO
        im = Image.open(BytesIO(jpeg_bytes)).convert("RGB")
        colors = im.getcolors(maxcolors=cap)
    except Exception:
        return None
    return None if colors is None else len(colors)


@case("5. 封面缩略图:注入真封面或剥离占位,绝不留模板白图")
def test_cover_thumbnail():
    deck = [{"layout": "cover", "title": "封面缩略图测试", "subtitle": "x"}]
    r = server.make_pptx(theme="navy-gold", slides=deck, filename="test_thumb")
    cover = server._cover_thumbnail({"slides": deck, "theme": "navy-gold"},
                                    server.THEMES["navy-gold"])
    with zipfile.ZipFile(r["path"]) as z:
        names = z.namelist()
        rels = z.read("_rels/.rels").decode("utf-8")
    if cover:
        assert "docProps/thumbnail.jpeg" in names, \
            "画得出封面就应注入 docProps/thumbnail.jpeg,实际: %s" % names
        with zipfile.ZipFile(r["path"]) as z:
            got = z.read("docProps/thumbnail.jpeg")
        assert got != _template_placeholder_bytes(), \
            "注入的必须是真封面,不得原样保留模板纯白占位图(len=%d)" % len(got)
        n_colors = _thumbnail_uniform_colors(got)
        assert n_colors is None or n_colors > 1, \
            "注入的封面缩略图不得是纯色图(去重颜色数=%r)" % n_colors
        assert 'Target="docProps/thumbnail.jpeg"' in rels, "注入后 .rels 应带 thumbnail 关系"
    else:
        assert "docProps/thumbnail.jpeg" not in names, \
            "画不出封面必须剥离模板占位缩略图,实际: %s" % names
        assert "thumbnail" not in rels, "剥离后 .rels 不得残留 thumbnail 关系: %s" % rels


# ── 6. 10 种 layout 全渲染 ──────────────────────────────────────────────
@case("6. 10 种 layout 全部渲染、页数对")
def test_all_layouts():
    deck = [
        {"layout": "cover", "title": "封面", "subtitle": "副", "date": "2026"},
        {"layout": "agenda", "title": "目录", "items": ["一", "二", "三"]},
        {"layout": "section", "title": "章节页"},
        {"layout": "bullets", "title": "要点", "bullets": ["a", "b"]},
        {"layout": "two_col", "title": "双栏", "leftTitle": "左", "left": ["L1"],
         "rightTitle": "右", "right": ["R1"]},
        {"layout": "kpi", "title": "指标", "items": [{"num": "100", "label": "x"},
                                                    {"num": "50%", "label": "y"}]},
        {"layout": "chart", "title": "图表", "chartType": "bar",
         "categories": ["Q1", "Q2", "Q3"], "series": [{"name": "营收", "data": [1, 2, 3]}]},
        {"layout": "table", "title": "表格", "headers": ["列1", "列2"],
         "rows": [["a", "b"], ["c", "d"]]},
        {"layout": "image", "title": "图片页", "bullets": ["说明"], "caption": "图注"},
        {"layout": "end", "title": "谢谢", "subtitle": "Q&A"},
    ]
    r = server.make_pptx(theme="creative-purple", slides=deck, filename="test_layouts")
    assert r.get("ok") is True, "全 layout 渲染失败: %r" % r
    assert r["slides"] == 10, "页数应为 10,实际 %r" % r["slides"]
    prs = Presentation(r["path"])
    assert len(prs.slides) == 10, "读到页数应为 10,实际 %d" % len(prs.slides)


# ── 7. slides 传成 JSON 字符串也兼容 ────────────────────────────────────
@case("7. slides 为 JSON 字符串时兼容")
def test_slides_json_string():
    deck = [{"layout": "cover", "title": "字符串入参"},
            {"layout": "bullets", "title": "页2", "bullets": ["x"]}]
    r = server.make_pptx(theme="business-blue", slides=json.dumps(deck, ensure_ascii=False),
                         filename="test_strslides")
    assert r.get("ok") is True, "JSON 字符串 slides 应被兼容: %r" % r
    assert r["slides"] == 2, "页数应为 2,实际 %r" % r["slides"]


# ── 8. 回归:不再产生调试落盘文件 ───────────────────────────────────────
@case("8. 回归:不产生 ~/_make_pptx_debug.json")
def test_no_debug_dump():
    # HOME 指向测试临时目录:清理与断言只落在临时区,绝不触碰真实用户主目录。
    home_patch = {"HOME": _TMP}
    if os.name == "nt":
        home_patch["USERPROFILE"] = _TMP
    with patch.dict(os.environ, home_patch):
        debug = os.path.join(os.path.expanduser("~"), "_make_pptx_debug.json")
        if os.path.exists(debug):
            os.remove(debug)  # 清掉旧版可能残留的,确保是干净判断
        server.make_pptx(theme="business-blue",
                         slides=[{"layout": "cover", "title": "debug 回归"}],
                         filename="test_nodebug")
        assert not os.path.exists(debug), "make_pptx 不应再写调试文件 %s" % debug


# ── 9. MCP 协议冒烟(子进程)─────────────────────────────────────────────
@case("9. MCP 协议:initialize / tools/list / tools/call")
def test_mcp_protocol():
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
         "params": {"name": "make_pptx",
                    "arguments": {"theme": "tech-dark", "filename": "test_mcp",
                                  "slides": [{"layout": "cover", "title": "MCP 测试"}]}}},
    ]
    stdin = "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in reqs)
    env = dict(os.environ)
    proc = subprocess.run(
        [sys.executable, os.path.join(_HERE, "server.py")],
        input=stdin.encode("utf-8"),
        env=env,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        timeout=60,
    )
    lines = [l for l in proc.stdout.decode("utf-8").splitlines() if l.strip()]
    resp = {}
    for l in lines:
        try:
            o = json.loads(l)
            resp[o.get("id")] = o
        except Exception:
            pass
    # initialize
    assert resp.get(1, {}).get("result", {}).get("serverInfo", {}).get("name") == "pinvou3-pptx", \
        "initialize 应返回 serverInfo.name=pinvou3-pptx,实际 %r" % resp.get(1)
    # tools/list 含 make_pptx
    tools = resp.get(2, {}).get("result", {}).get("tools", [])
    assert any(t.get("name") == "make_pptx" for t in tools), "tools/list 应含 make_pptx,实际 %r" % tools
    # tools/call 返回 ok 的产物
    content = resp.get(3, {}).get("result", {}).get("content", [])
    assert content, "tools/call 应有 content,实际 %r" % resp.get(3)
    payload = json.loads(content[0]["text"])
    assert payload.get("ok") is True and os.path.isfile(payload["path"]), \
        "tools/call(make_pptx) 应生成文件,实际 %r" % payload


def _run_mcp_stdio(extra_args, call_arguments, env=None, timeout=60):
    messages = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
        {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
         "params": {"name": "make_pptx", "arguments": call_arguments}},
    ]
    stdin = "".join(json.dumps(m, ensure_ascii=False) + "\n" for m in messages)
    proc = subprocess.Popen(
        [sys.executable, "-B", _SERVER_PATH, *extra_args],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        env=env,
    )
    try:
        out, err = proc.communicate(input=stdin.encode("utf-8"), timeout=timeout)
    except Exception:
        proc.kill()
        proc.wait(timeout=10)
        raise
    by_id = {}
    for line in out.decode("utf-8").splitlines():
        line = line.strip()
        if line:
            obj = json.loads(line)
            if isinstance(obj, dict) and "id" in obj:
                by_id[obj["id"]] = obj
    return proc.returncode, by_id, err.decode("utf-8", errors="replace")


@case("会话子进程: --session-artifacts-dir 旗标决定落盘且不写 env 回退目录")
def test_mcp_session_output():
    arguments = {"filename": "same-output", "slides": [{"layout": "cover", "title": "MCP 测试"}]}
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        fallback = os.path.join(root, "env-fallback", "artifacts")
        env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": fallback}
        outputs = []
        for session in ("session-a", "session-b"):
            destination = os.path.normpath(
                os.path.join(root, "sessions-${literal}", session, "artifacts")
            )
            rc, resp, stderr = _run_mcp_stdio(
                ["--session-artifacts-dir=" + destination], arguments, env=env
            )
            assert rc == 0, stderr
            assert resp[1]["result"]["serverInfo"]["name"] == "pinvou3-pptx", resp.get(1)
            tools = resp[2]["result"]["tools"]
            assert tools == server.TOOL_DEFS, "tools/list schema surface must be unchanged"
            payload = json.loads(resp[3]["result"]["content"][0]["text"])
            assert payload["ok"], payload
            assert payload["path"] == os.path.join(destination, "same-output.pptx"), payload
            assert os.path.normpath(payload["path"]) == payload["path"]
            assert len(Presentation(payload["path"]).slides) == 1
            assert os.listdir(destination) == ["same-output.pptx"], os.listdir(destination)
            outputs.append(payload["path"])
        assert len(set(outputs)) == 2
        assert not os.path.lexists(fallback), "旗标目录生效时不得向 env 回退目录写入"


# ── 10. 非法 JSON 抢救 + 彻底空报错(本次修复:模型大纲一长常生成坏 JSON)──
@case("10. 非法 JSON 抢救 / 空则 ok:False")
def test_malformed_json_salvage():
    # 模型常见错:某个对象提前闭合,后面字段悬空在对象外 → 严格 json.loads 失败
    bad = ('[{"layout":"cover","title":"标题页"},'
           '{"layout":"two_col","title":"双栏","leftTitle":"左","left":["L1"]},'  # 提前闭合
           '"rightTitle":"右","right":["R1"]},'                                    # 悬空(非法)
           '{"layout":"bullets","title":"要点","bullets":["a","b"]},'
           '{"layout":"end","title":"谢谢"}]')
    import json as _json
    try:
        _json.loads(bad)
        assert False, "测试数据应该是非法 JSON"
    except ValueError:
        pass
    r = server.make_pptx(theme="business-blue", slides=bad, filename="test_salvage")
    assert r.get("ok") is True, "非法 JSON 应被抢救而非失败: %r" % r
    # 恰好 4 个合法顶层对象被救回(cover/two_col/bullets/end),坏的悬空片段
    # 跳过 —— 扫描器只收平衡的 {...},结果确定,钉死精确页数。
    assert r["slides"] == 4, "应恰好抢救出 4 页,实际 %r" % r["slides"]
    # 彻底空 / 无法解析 → ok:False(loud error,不静默出空 PPT)
    for empty in ["", "[]", "不是json也不是数组", None]:
        r2 = server.make_pptx(theme="business-blue", slides=empty, filename="test_empty")
        assert r2.get("ok") is False and r2.get("error"), \
            "空/无法解析的 slides 应返回 ok:False+error,实际 %r(输入 %r)" % (r2, empty)


# ── 11. slides schema must be a per-layout anyOf (regression pin: the flat
#        single-object items only required layout, so constrained decoding
#        channels dropped every optional content field; the per-branch
#        required is the mitigation) ──
@case("11. slides inputSchema per-layout anyOf pinned (branch type/required/enum partition)")
def test_slides_schema_items_pin():
    schema = server.TOOL_DEFS[0]["inputSchema"]["properties"]["slides"]
    assert schema.get("type") == "array", "slides must be an array, got %r" % schema.get("type")
    items = schema.get("items")
    assert isinstance(items, dict) and items, "slides must carry non-empty items (Kimi-channel decoders complete an itemless array to []), got %r" % items
    # The items node must be an anyOf union with no type sibling (MFJS:
    # type must not sit on the same level as anyOf).
    assert "type" not in items, "anyOf must not share its level with type, got keys %r" % sorted(items)
    branches = items.get("anyOf")
    assert isinstance(branches, list) and branches, "items must be an anyOf union, got %r" % branches
    # One branch per layout. The count is the layout set, NOT a budget
    # boundary: the constrained-route resource budgets are aligned to the
    # walle conf.go source defaults since 2026-11-05 (anyOf ≤ 500
    # branches, ≤ 3000 properties, depth ≤ 30) and are the shipped caps
    # since the 2026-11-24 close-out re-pin landed the T11 engine batch
    # (CodeWhale #143–#146) on the parent gitlink — adding a layout is an
    # ordinary branch addition.
    assert len(branches) == len(server.LAYOUTS), \
        "one branch per layout (%d), got %d" % (len(server.LAYOUTS), len(branches))
    # Per-branch required = exactly the fields the renderer reads and draws
    # a blank body without; pure-decoration fields stay optional (the probe's
    # all-fields-required control produced blank values + enum guessing).
    # 2026-11-05 required final ruling: a field may be required only when
    # leaving it blank is a business error. agenda/end render semantically
    # complete fallback pages (table of contents / thank you) for a blank
    # title, so title left those branches' required; the other 8 branches
    # are unchanged.
    expected_required = {
        "cover": ["layout", "title"],
        "agenda": ["layout", "items"],
        "section": ["layout", "title"],
        "bullets": ["layout", "title", "bullets"],
        "two_col": ["layout", "title", "left", "right"],
        "kpi": ["layout", "title", "items"],
        "chart": ["layout", "title", "categories", "series"],
        "table": ["layout", "title", "headers", "rows"],
        "image": ["layout", "title"],
        "end": ["layout"],
    }
    seen = []
    for i, branch in enumerate(branches):
        assert branch.get("type") == "object", \
            "branch %d must be an explicit type:object, got %r" % (i, branch.get("type"))
        props = branch.get("properties")
        assert isinstance(props, dict) and props, "branch %d must declare properties" % i
        required = branch.get("required")
        assert isinstance(required, list) and required, "branch %d must declare required" % i
        assert required[0] == "layout", "branch %d required must start with layout, got %r" % (i, required)
        assert set(required) <= set(props), \
            "branch %d required must name declared properties, diff %r" % (i, set(required) - set(props))
        enum = props.get("layout", {}).get("enum")
        assert isinstance(enum, list) and len(enum) == 1, \
            "branch %d layout enum must be a single value, got %r" % (i, enum)
        layout = enum[0]
        assert layout in server.LAYOUTS, "branch %d names unknown layout %r" % (i, layout)
        assert required == expected_required[layout], \
            "layout %s required must be %r, got %r" % (layout, expected_required[layout], required)
        seen.append(layout)
    assert sorted(seen) == sorted(server.LAYOUTS), \
        "branch layout enums must partition LAYOUTS exactly, diff %r" % (set(seen) ^ set(server.LAYOUTS))
    def _branch_of(layout):
        return next(b for b in branches if b["properties"]["layout"]["enum"] == [layout])
    # The chartType enum must match the _CHART_TYPES render table exactly.
    chart = _branch_of("chart")
    assert set(chart["properties"]["chartType"].get("enum") or []) == set(server._CHART_TYPES), \
        "chartType.enum must match _CHART_TYPES exactly, got %r vs %r" % (
            chart["properties"]["chartType"].get("enum"), sorted(server._CHART_TYPES))
    # Field inventory: the union of branch properties must be exactly the 17
    # declared fields (a dropped field = the model loses that field's
    # guidance; an unregistered extra field = drift).
    union = set()
    for branch in branches:
        union |= set(branch["properties"])
    expected = {"layout", "title", "subtitle", "date", "items", "bullets", "leftTitle", "left",
                "rightTitle", "right", "chartType", "categories", "series", "headers", "rows",
                "caption", "image"}
    assert union == expected, \
        "branch properties must cover exactly the %d declared fields, diff %r" % (len(expected), union ^ expected)
    # Every nested array must carry concretely typed items (guard class:
    # reintroducing an itemless array must turn red here).
    def _assert_typed(node, path):
        if not isinstance(node, dict) or node.get("type") != "array":
            return
        sub = node.get("items")
        assert isinstance(sub, dict) and sub, "%s is missing items" % path
        if sub.get("type") in ("array", "object", "string", "number"):
            if sub.get("type") == "array":
                _assert_typed(sub, path + ".items")
        elif "anyOf" in sub:
            for i, br in enumerate(sub["anyOf"]):
                assert br.get("type"), "%s.anyOf[%d] lacks a concrete type" % (path, i)
        else:
            assert False, "%s.items lacks a concrete type: %r" % (path, sub.get("type"))
    for branch in branches:
        layout = branch["properties"]["layout"]["enum"][0]
        for key, sub in branch["properties"].items():
            _assert_typed(sub, "branch(%s).properties.%s" % (layout, key))
    # series.data's numeric array and rows' 2-D array are the two deepest
    # spots; pin their shapes separately. name stays optional: single-series
    # charts hide the legend, so a forced invented name is friction, and the
    # renderer falls back to "" either way.
    series_items = chart["properties"]["series"]["items"]
    assert series_items.get("required") == ["data"], "series items.required must be ['data'], got %r" % series_items.get("required")
    assert series_items["properties"]["data"]["items"] == {"type": "number"}, "series.data items must be number"
    rows = _branch_of("table")["properties"]["rows"]
    assert rows["items"]["type"] == "array" and rows["items"]["items"] == {"type": "string"}, \
        "rows must be a 2-D string array, got %r" % rows
    # The items anyOf dict branch must not require num: agenda pages draw
    # their own ordinals, so a label-only dict is a legal entry.
    for layout in ("agenda", "kpi"):
        items_anyof = _branch_of(layout)["properties"]["items"]["items"]["anyOf"]
        dict_branch = next(br for br in items_anyof if br.get("type") == "object")
        assert "required" not in dict_branch, \
            "%s items dict branch must not require num, got %r" % (layout, dict_branch.get("required"))


# ── 12. explicit-null optional-field safety (DeepSeek strict rewrites every
#        property required+nullable, so the model explicitly sends
#        "field": null for unused fields; the renderer must fall back to
#        defaults instead of blowing up the page) ──
@case("12. explicit-null optional fields render with no error placeholder pages and no literal None")
def test_explicit_null_fields_render():
    deck = _deck(
        {"layout": "cover", "title": None, "subtitle": None, "date": None},
        {"layout": "agenda", "title": None, "items": None},
        {"layout": "section", "title": None},
        {"layout": "bullets", "title": None, "bullets": None},
        {"layout": "two_col", "title": None, "leftTitle": None, "left": None,
         "rightTitle": None, "right": None},
        {"layout": "kpi", "title": None, "items": [{"num": None, "label": None}, "68%"]},
        {"layout": "chart", "title": None, "chartType": None, "categories": None, "series": None},
        {"layout": "table", "title": None, "headers": None, "rows": None},
        {"layout": "image", "title": None, "bullets": None, "caption": None, "image": None},
        {"layout": "end", "title": None, "subtitle": None},
    )
    r = server.make_pptx(theme="business-blue", slides=deck, filename="test_null_fields")
    assert r.get("ok") is True, "all-null optional fields must render ok=True, got %r" % r
    assert r["slides"] == 10, "slide count must be 10, got %r" % r["slides"]
    prs = Presentation(r["path"])
    texts = [shape.text_frame.text
             for slide in prs.slides for shape in slide.shapes if shape.has_text_frame]
    joined = "\n".join(texts)
    assert "本页渲染失败" not in joined, "no page may render as a failure: %s" % joined[:300]
    assert "None" not in joined, "null must not render as a literal None: %r" % [t for t in texts if "None" in t]
    # A null title must fall back to each layout's default title; a kpi
    # string element (allowed by the schema anyOf) renders as the big number.
    assert "未命名演示" in joined and "谢谢" in joined, "cover/end null titles must fall back to the default titles"
    assert "68%" in joined, "kpi string elements must render as the big number"


# ── 13. numeric 0 and dict-form items: the items anyOf allows {num,label},
#        and num/label fall back on None only — a numeric 0 is valid data
#        that the `or` idiom would swallow into a blank card; an agenda dict
#        element must not render as a dict repr either. ──
@case("13. kpi numeric 0 and agenda dict items render as data")
def test_falsy_and_dict_items_render():
    deck = _deck(
        {"layout": "kpi", "title": "指标",
         "items": [{"num": 0, "label": "增长"}, {"num": 5, "label": None}]},
        {"layout": "agenda", "title": None,
         "items": [{"num": "68%", "label": "满意度"}, "前言"]},
    )
    r = server.make_pptx(theme="business-blue", slides=deck, filename="test_falsy_items")
    assert r.get("ok") is True, "numeric 0 / dict items must render ok=True, got %r" % r
    assert r["slides"] == 2, "slide count must be 2, got %r" % r["slides"]
    prs = Presentation(r["path"])
    texts = [shape.text_frame.text
             for slide in prs.slides for shape in slide.shapes if shape.has_text_frame]
    joined = "\n".join(texts)
    assert "本页渲染失败" not in joined, "no page may render as a failure: %s" % joined[:300]
    # A numeric 0 must render as its own "0" text box (agenda ordinals are
    # "01"/"02", which do not count).
    assert "0" in texts, "kpi numeric 0 must not be swallowed by `or` into a blank card, got text frames %r" % texts
    assert "5" in texts, "kpi numeric 5 must render normally, got text frames %r" % texts
    # An agenda dict element renders as "num label", never a dict repr.
    assert "满意度" in joined and "68%" in joined, "agenda dict items must render num/label: %r" % texts
    # Pin the exact rendered pair instead of a brace/apostrophe ban (a
    # legitimate fixture could contain either); the dict repr would appear
    # verbatim as "{'num': '68%', 'label': '满意度'}".
    assert "68% 满意度" in joined, "agenda dict element must render as its num label pair, got %r" % texts
    assert "{'num'" not in joined, "agenda must not render a dict repr: %r" % texts
    assert "前言" in joined, "agenda string elements must render verbatim"


# ── 14. null array elements: schema-illegal but the JSON-string salvage path
#        bypasses schema validation, so a null element must neither leak
#        str(None) into a slide nor crash into the per-page error guard. ──
@case("14. null array elements render as fallbacks, never None or error pages")
def test_null_array_elements_are_safe():
    deck = _deck(
        {"layout": "bullets", "title": "空要点", "bullets": ["第一", None]},
        {"layout": "kpi", "title": "空指标",
         "items": [None, {"num": "1", "label": "存活"}]},
        {"layout": "agenda", "title": None, "items": [None, {"label": "只标签"}, "文字"]},
        {"layout": "table", "title": "空表格", "headers": [None, "表头"], "rows": [None, ["格子"]]},
        {"layout": "chart", "title": "空图表", "chartType": "bar",
         "categories": ["Q1"], "series": [None, {"name": "系列", "data": [1]}]},
    )
    r = server.make_pptx(theme="business-blue", slides=deck, filename="test_null_elements")
    assert r.get("ok") is True, "null elements must render ok=True, got %r" % r
    assert r["slides"] == 5, "slide count must be 5, got %r" % r["slides"]
    prs = Presentation(r["path"])
    texts = [shape.text_frame.text
             for slide in prs.slides for shape in slide.shapes if shape.has_text_frame]
    cells = [cell.text
             for slide in prs.slides for shape in slide.shapes
             if getattr(shape, "has_table", False) and shape.has_table
             for row in shape.table.rows for cell in row.cells]
    joined = "\n".join(texts + cells)
    assert "本页渲染失败" not in joined, "no page may render as a failure: %s" % joined[:300]
    assert "None" not in joined, "str(None) must never reach a slide, got %r" % (texts + cells)
    # The surviving sibling elements must still render (table content lives
    # in table cells; the chart's surviving series count is read off the
    # chart object — neither appears in plain text frames).
    for needle in ("第一", "存活", "只标签", "文字", "格子", "表头"):
        assert needle in joined, "element %r must survive its null siblings, got %r" % (needle, joined[:300])
    charts = [shape.chart for slide in prs.slides for shape in slide.shapes
              if getattr(shape, "has_chart", False) and shape.has_chart]
    assert len(charts) == 1, "exactly one chart must render, got %r" % len(charts)
    assert len(charts[0].plots[0].series) == 1, "the null series must be dropped, leaving 1, got %r" % len(charts[0].plots[0].series)


# ── 15. non-string salvage garbage: the JSON-string salvage path bypasses
#        schema validation, so any element type can arrive. Every element
#        lane drops what it cannot render (kept in lockstep with the
#        series/rows filters): string items where strings are expected,
#        (str, dict) items in the shared items anyOf — dropped before the
#        agenda ordinals are numbered, and string-only chart categories —
#        with every series dropping the same positions as the labels. ──
@case("15. non-string salvage elements are dropped, never rendered as reprs or phantom slots")
def test_non_string_salvage_elements_are_dropped():
    deck = _deck(
        {"layout": "bullets", "title": "标量要点", "bullets": ["文字", True, 3.5, ["嵌"], {"k": "v"}]},
        {"layout": "two_col", "title": "两栏", "leftTitle": "左",
         "left": {"a": 1}, "right": ["右", None, 2]},
        {"layout": "agenda", "title": None, "items": "not-a-list"},
        {"layout": "agenda", "title": None, "items": [None, "唯一", ["嵌"], 7]},
        {"layout": "kpi", "title": "指标", "items": [["嵌"], {"num": "1", "label": "存活"}]},
        {"layout": "chart", "title": "空图表", "chartType": "bar",
         "categories": ["Q1", None, "Q3"], "series": [{"name": "系列", "data": [10, 20, 30]}]},
    )
    r = server.make_pptx(theme="business-blue", slides=deck, filename="test_salvage_elements")
    assert r.get("ok") is True, "salvage garbage must render ok=True, got %r" % r
    assert r["slides"] == 6, "slide count must be 6, got %r" % r["slides"]
    prs = Presentation(r["path"])
    texts = [shape.text_frame.text
             for slide in prs.slides for shape in slide.shapes if shape.has_text_frame]
    joined = "\n".join(texts)
    assert "本页渲染失败" not in joined, "no page may render as a failure: %s" % joined[:300]
    for needle in ("True", "3.5", "['嵌']", "{'k': 'v'}", "{'a': 1}", "not-a-list", "None"):
        assert needle not in joined, "salvage repr %r must never reach a slide, got %r" % (needle, joined[:400])
    # Surviving real content must still render.
    for needle in ("文字", "右", "唯一", "存活"):
        assert needle in joined, "element %r must survive its garbage siblings, got %r" % (needle, joined[:400])
    # A string-valued items renders nothing (no per-character ordinals), and
    # garbage elements must not consume agenda ordinals: "唯一" is the only
    # item on its page, so exactly one ordinal ("01") may exist there.
    agenda_page = prs.slides[3]
    agenda_texts = [shape.text_frame.text for shape in agenda_page.shapes if shape.has_text_frame]
    ordinals = [t for t in agenda_texts if t in ("01", "02", "03", "04", "05", "06")]
    assert ordinals == ["01"], "dropped elements must not consume agenda ordinals, got %r" % agenda_texts
    # Null/garbage categories are dropped from the chart axis, and every
    # series drops the SAME positions its labels drop: Q3 must keep its own
    # value (30), not the shifted 20 — read labels and values back together
    # off the saved file (already-shortened data cannot catch the shift).
    charts = [shape.chart for slide in prs.slides for shape in slide.shapes
              if getattr(shape, "has_chart", False) and shape.has_chart]
    assert len(charts) == 1, "exactly one chart must render, got %r" % len(charts)
    plot = charts[0].plots[0]
    got_categories = list(plot.categories)
    assert got_categories == ["Q1", "Q3"], "null categories must be dropped, got %r" % got_categories
    got_values = [float(v) for v in plot.series[0].values]
    assert got_values == [10.0, 30.0], \
        "series values must drop the dropped label positions, got %r" % got_values


# ── 16. 画不出封面时的剥离回归(monkeypatch 强制 None,与机器字体无关):
#         模板纯白占位缩略图必须被剥掉且 .rels 无悬空关系,
#         包 XML 仍然良构、python-pptx 仍能打开(产物卡回退紧凑态靠它)。 ──
@case("16. 无封面时剥离模板占位缩略图,.rels 无悬空关系,包仍合法")
def test_strip_placeholder_when_no_cover():
    original = server._cover_thumbnail
    server._cover_thumbnail = lambda spec, th: None  # 模拟无字体/无 Pillow
    try:
        r = server.make_pptx(theme="business-blue",
                             slides=[{"layout": "cover", "title": "剥离回归"}],
                             filename="test_strip_thumb")
    finally:
        server._cover_thumbnail = original
    assert r.get("ok") is True, "剥离路径不得影响主产物: %r" % r
    with zipfile.ZipFile(r["path"]) as z:
        names = z.namelist()
        rels_bytes = z.read("_rels/.rels")
        ct_bytes = z.read("[Content_Types].xml")
    assert "docProps/thumbnail.jpeg" not in names, \
        "无封面时包里不得残留 docProps/thumbnail.jpeg,实际: %s" % names
    # 包内 XML 必须良构(剥离用正则删关系,坏包会让 PowerPoint 打不开)。
    import xml.etree.ElementTree as ET
    ET.fromstring(rels_bytes)
    ET.fromstring(ct_bytes)
    assert b"thumbnail" not in rels_bytes, \
        ".rels 不得残留悬空的 thumbnail 关系: %s" % rels_bytes
    prs = Presentation(r["path"])  # 能打开 = 剥离后的包仍是合法 pptx
    assert len(prs.slides) == 1, "剥离后页数应为 1,实际 %d" % len(prs.slides)


# ── 17. 封面绘制失败必须兜底返回 None(而非抛异常):render() 只认 None 才走
#         占位剥离,绘制中途抛上去会绕过剥离、让模板白图复活。 ──
@case("17. 封面绘制异常兜底返回 None,剥离路不被绕过")
def test_cover_thumbnail_draw_failure_returns_none():
    # th 缺全部颜色键 → 绘制第一步 KeyError;兜底后必须返回 None 而不是抛上去
    assert server._cover_thumbnail({"slides": [{"layout": "cover", "title": "x"}]}, {}) is None


def _pptx_text(path):
    prs = Presentation(path)
    return "\n".join(
        shape.text_frame.text
        for slide in prs.slides
        for shape in slide.shapes
        if shape.has_text_frame
    )


@case("env 会话路径: 无旗标时同样走隐藏 stage 与不覆盖发布")
def test_env_artifacts_staging_and_collision():
    deck = [{"layout": "cover", "title": "env 模式"}]
    r1 = server.make_pptx(slides=deck, filename="env-result")
    r2 = server.make_pptx(slides=deck, filename="env-result")
    assert r1["ok"] and r2["ok"], (r1, r2)
    assert r1["path"] != r2["path"]
    assert os.path.basename(r1["path"]) == "env-result.pptx", r1["path"]
    assert os.path.basename(r2["path"]) == "env-result(1).pptx", r2["path"]
    art = os.path.dirname(r1["path"])
    assert sorted(os.listdir(art)) == ["env-result(1).pptx", "env-result.pptx"], os.listdir(art)

    def render_then_fail(_spec, path):
        with open(path, "wb") as f:
            f.write(b"partial")
        raise OSError("injected partial render failure")

    with patch.object(server, "render", side_effect=render_then_fail):
        failed = server.make_pptx(slides=deck, filename="never-visible")
    assert not failed["ok"], failed
    assert "never-visible.pptx" not in os.listdir(art)
    assert not any(name.startswith(".pptx-") for name in os.listdir(art)), os.listdir(art)


@case("会话模式: 返回路径为词法归一后的规范路径")
def test_returned_path_is_lexically_normalized():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        raw = os.path.join(root, "sessions") + "/./" + os.path.join("controlled", "artifacts") + "//"
        with patch.object(server, "_session_artifacts_dir", raw):
            r = server.make_pptx(slides=[{"layout": "cover", "title": "归一"}], filename="norm")
        assert r["ok"], r
        assert r["path"] == os.path.normpath(r["path"]), r["path"]
        assert "/./" not in r["path"] and "//" not in r["path"], r["path"]


@case("发布回退: 非 EEXIST 的 os.link 失败绝不覆盖已有产物")
def test_publish_claim_non_eexist_fallback_preserves_original():
    for err in (ENOTSUP, errno.EPERM, errno.EXDEV, errno.EACCES):
        with tempfile.TemporaryDirectory(dir=_TMP) as root:
            existing = os.path.join(root, "result.pptx")
            with open(existing, "wb") as f:
                f.write(b"ORIGINAL")
            pending = os.path.join(root, "pending.pptx")
            with open(pending, "wb") as f:
                f.write(b"NEW PAYLOAD")
            with patch.object(os, "link", side_effect=OSError(err, os.strerror(err))):
                out = server._publish_claim(pending, root, "result", ".pptx")
            assert os.path.basename(out) == "result(1).pptx", (err, out)
            assert not os.path.lexists(pending), "回退拷贝完成后临时文件应已清理"
            with open(existing, "rb") as f:
                assert f.read() == b"ORIGINAL", "已有产物被覆盖: err=%r" % err
            with open(out, "rb") as f:
                assert f.read() == b"NEW PAYLOAD"


@case("发布回退: 收尾 unlink 失败不翻转已完成的发布")
def test_stage_unlink_failure_after_fallback_publish_still_succeeds():
    # 回归钉:O_EXCL 回退里删除 stage pending 的收尾 unlink 若抛出非
    # FileNotFoundError 的 OSError(如 Windows AV/索引器短暂锁住新文件 —— 正是
    # 回退针对的无硬链接/沙箱环境),不得把已完成的发布翻转成 ok:False + 抢占
    # 重复后缀名的重试。stage 目录由调用方的 TemporaryDirectory 清理兜底,
    # 收尾 unlink 本身是冗余的,必须容忍所有 OSError。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        existing = os.path.join(root, "result.pptx")
        with open(existing, "wb") as f:
            f.write(b"ORIGINAL")
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"NEW PAYLOAD")
        real_unlink = os.unlink

        def flaky_unlink(path, *args, **kwargs):
            if os.path.abspath(str(path)) == os.path.abspath(pending):
                raise PermissionError(errno.EACCES, "fixture AV/indexer lock")
            return real_unlink(path, *args, **kwargs)

        with patch.object(os, "link", side_effect=OSError(ENOTSUP, "unsupported")):
            with patch.object(os, "unlink", side_effect=flaky_unlink):
                out = server._publish_claim(pending, root, "result", ".pptx")
        assert os.path.basename(out) == "result(1).pptx", out
        assert os.path.isfile(out), out
        with open(out, "rb") as f:
            assert f.read() == b"NEW PAYLOAD", out
        with open(existing, "rb") as f:
            assert f.read() == b"ORIGINAL", out


@case("发布回退: 无硬链接时连续两次同名调用生成两个独立产物")
def test_linkless_sequential_calls_get_distinct_paths():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        with patch.object(server, "_session_artifacts_dir", root):
            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
                r1 = server.make_pptx(
                    slides=[{"layout": "cover", "title": "第一轮标题"}], filename="result"
                )
                first_bytes = open(r1["path"], "rb").read() if r1["ok"] else b""
                r2 = server.make_pptx(
                    slides=[{"layout": "cover", "title": "第二轮标题"}], filename="result"
                )
            assert r1["ok"] and r2["ok"], (r1, r2)
            assert r1["path"] != r2["path"]
            assert sorted(os.path.basename(p) for p in (r1["path"], r2["path"])) == sorted(
                ["result.pptx", "result(1).pptx"]
            )
            assert open(r1["path"], "rb").read() == first_bytes, "第一次产物内容不得被第二次调用改动"
            assert "第二轮标题" in _pptx_text(r2["path"]) and "第一轮标题" in _pptx_text(r1["path"])


@case("发布回退: 真实权限错误立即抛出且不留半成品或 stage")
def test_publish_claim_real_permission_error_propagates():
    real_open = os.open

    def deny_create(path, flags, *args, **kwargs):
        if flags & os.O_CREAT:
            raise PermissionError(errno.EACCES, "permission denied")
        return real_open(path, flags, *args, **kwargs)

    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"data")
        with patch.object(os, "link", side_effect=OSError(ENOTSUP, "unsupported")):
            with patch.object(os, "open", side_effect=deny_create):
                with _assert_raises(PermissionError):
                    server._publish_claim(pending, root, "result", ".pptx")

        dest = os.path.join(root, "out")
        with patch.object(server, "_session_artifacts_dir", dest):
            with patch.object(os, "link", side_effect=OSError(errno.EPERM, "denied")):
                with patch.object(os, "open", side_effect=deny_create):
                    failed = server.make_pptx(
                        slides=[{"layout": "cover", "title": "权限拒绝"}], filename="result"
                    )
        assert failed["ok"] is False, failed
        assert os.listdir(dest) == [], os.listdir(dest)


@unittest.skipIf(os.name != "posix" or not hasattr(os, "symlink"),
                 "posix symlink semantics required")
@case("发布回退: O_EXCL 回退不穿透已有悬空符号链接")
def test_publish_claim_dangling_symlink_on_linkless_fs():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "missing-target")
        link = os.path.join(root, "result.pptx")
        os.symlink(target, link)
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"payload")
        with patch.object(os, "link", side_effect=OSError(errno.EXDEV, "cross-device")):
            out = server._publish_claim(pending, root, "result", ".pptx")
        assert os.path.basename(out) == "result(1).pptx", out
        assert os.path.islink(link), "悬空符号链接不得被替换"
        assert not os.path.exists(target), "不得向悬空链接目标写入"


@case("发布回退: 悬空符号链接在 os.open 前即视为占用(Windows 语义钉)")
def test_fallback_preflight_skips_dangling_symlink_without_open():
    # Windows os.open(O_CREAT|O_EXCL) maps to CreateFile(CREATE_NEW) which
    # follows a dangling symlink and creates its target (CPython #160446).
    # The lexists preflight must skip the occupied candidate before calling
    # os.open at all; on POSIX old code would still call os.open(link) and
    # rely on EEXIST, so this assertion catches removing the preflight.
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        link = os.path.join(root, "result.pptx")
        _dangling_link(link, os.path.join(root, "missing-target"))
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"payload")
        opened = []
        real_open = os.open

        def spy_open(path, flags, *args, **kwargs):
            opened.append(path)
            return real_open(path, flags, *args, **kwargs)

        with patch.object(os, "link", side_effect=OSError(errno.EXDEV, "cross-device")):
            with patch.object(os, "open", side_effect=spy_open):
                out = server._publish_claim(pending, root, "result", ".pptx")
        assert out == os.path.join(root, "result(1).pptx"), out
        assert opened == [out], opened
        assert os.path.islink(link), "悬空符号链接不得被替换"
        assert not os.path.exists(os.path.join(root, "missing-target"))


@case("发布回退: open 后候选被换成悬空链接时 lstat 复核跳过、fd 关闭、取下一空位")
def test_fallback_post_open_lstat_race_skips_swapped_candidate():
    # 变异钉:lexists 预检通过后、os.open 持有 fd 期间,候选名被并发换成悬空
    # 符号链接(Windows CREATE_NEW 会穿透创建链接目标,CPython #160446)。
    # open 后的 lstat 复核必须认出非普通文件、关闭 fd 并取下一个空位 —— 删掉
    # 该复核块,本测试必须变红(payload 写进被换掉的 inode,发布名停在候选上)。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        candidate = os.path.join(root, "result.pptx")
        link_target = os.path.join(root, "missing-target")
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"FULL PAYLOAD")

        def open_fd_count():
            return len(os.listdir("/proc/self/fd"))

        captured = {}
        real_open = os.open

        def open_then_swap(path, flags, *args, **kwargs):
            fd = real_open(path, flags, *args, **kwargs)
            if os.path.abspath(str(path)) == os.path.abspath(candidate):
                captured["fd"] = fd
                # 返回前把新建文件换成悬空符号链接(模拟 open 前后竞态)。
                os.remove(path)
                os.symlink(link_target, path)
            return fd

        # lexists 一律 False:预检帮不上忙,必须靠 open 后的 lstat 复核兜底。
        fds_before = open_fd_count()
        with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
            with patch.object(os.path, "lexists", return_value=False):
                with patch.object(os, "open", side_effect=open_then_swap):
                    out = server._publish_claim(pending, root, "result", ".pptx")
        # 被污染的候选被跳过,发布落到下一个空位。
        assert os.path.basename(out) == "result(1).pptx", out
        # 悬空链接本体保持原样:未被写穿、目标也从未被创建。
        assert os.path.islink(candidate), "候选处的悬空符号链接不得被替换"
        assert not os.path.exists(candidate)
        assert not os.path.exists(link_target), "不得通过悬空链接向目标写入"
        # 发布的文件带完整 payload。
        with open(out, "rb") as f:
            assert f.read() == b"FULL PAYLOAD"
        # fd 卫生:被放弃候选的 fd 必须已关闭(/proc/self/fd 计数复原;
        # 无 /proc 的平台退回 EBADF 探测)。
        assert "fd" in captured, "spy 必须捕获到被污染候选的 fd"
        if os.path.isdir("/proc/self/fd"):
            assert open_fd_count() == fds_before, "放弃候选的 fd 泄漏"
        else:
            try:
                os.close(captured["fd"])
            except OSError:
                pass
            else:
                raise AssertionError("放弃候选的 fd 必须已由 server 关闭")


@case("发布回退: open 后 lstat 失败时放弃候选、关闭 fd、优雅失败")
def test_fallback_post_open_lstat_failure_abandons_candidate_and_closes_fd():
    # 变异钉:fd_owned 标志初始化若被改坏(如 fd_owned = False),lstat 抛错的
    # 放弃路径不再走 except BaseException 里的 os.close → fd 泄漏。原套件在该
    # 变异下全绿(缺口)。镜像 post-open-lstat-race 测试的 os.open spy +
    # /proc/self/fd 记账(无 /proc 平台退回 EBADF 探测),但强制 os.lstat 对
    # 候选抛错一次:候选必须被放弃、fd 关闭、无可见残留,发布以注入错误优雅失败。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        candidate = os.path.join(root, "result.pptx")
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"PAYLOAD")

        def open_fd_count():
            return len(os.listdir("/proc/self/fd"))

        captured = {}
        real_open = os.open
        real_lstat = os.lstat

        def spy_open(path, flags, *args, **kwargs):
            fd = real_open(path, flags, *args, **kwargs)
            if os.path.abspath(str(path)) == os.path.abspath(candidate):
                captured["fd"] = fd
            return fd

        def lstat_raises_for_candidate(path, *args, **kwargs):
            if os.path.abspath(str(path)) == os.path.abspath(candidate):
                raise OSError(errno.EIO, "fixture lstat failure")
            return real_lstat(path, *args, **kwargs)

        fds_before = open_fd_count()
        raised = None
        # lexists 一律 False:预检短路,唯一在飞的 lstat 就是 open 后的复核。
        with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
            with patch.object(os.path, "lexists", return_value=False):
                with patch.object(os, "open", side_effect=spy_open):
                    with patch.object(os, "lstat", side_effect=lstat_raises_for_candidate):
                        try:
                            server._publish_claim(pending, root, "result", ".pptx")
                        except OSError as exc:
                            raised = exc
        assert raised is not None, "lstat 失败必须让发布以 OSError 优雅失败"
        assert "fixture lstat failure" in str(raised), raised
        # 候选被放弃清理:不留下已占用的可见名,pending 保持原样(stage 兜底)。
        assert not os.path.lexists(candidate), "放弃的候选不得留下可见残留"
        assert os.listdir(root) == ["pending.pptx"], os.listdir(root)
        # fd 卫生(与 race 测试同口径):fd 必须已关闭。
        assert "fd" in captured, "spy 必须捕获到候选的 fd"
        if os.path.isdir("/proc/self/fd"):
            assert open_fd_count() == fds_before, "lstat 失败路径的 fd 泄漏"
        else:
            try:
                os.close(captured["fd"])
            except OSError:
                pass
            else:
                raise AssertionError("候选的 fd 必须已由 server 关闭")


@case("发布回退: 拷贝中途失败清理已占用文件名并抛错")
def test_publish_claim_partial_copy_cleans_claimed_output():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        pending = os.path.join(root, "pending.pptx")
        with open(pending, "wb") as f:
            f.write(b"complete")

        def partial_copy(source, dest, length=0):
            dest.write(b"half")
            raise OSError("injected copy failure")

        with patch.object(os, "link", side_effect=OSError(ENOTSUP, "unsupported")):
            with patch.object(server.shutil, "copyfileobj", side_effect=partial_copy):
                with _assert_raises(OSError):
                    server._publish_claim(pending, root, "result", ".pptx")
        assert os.listdir(root) == ["pending.pptx"], os.listdir(root)


@case("发布并发: 无硬链接文件系统上 8 线程同名并发得到 8 份独立完整产物")
def test_eight_threads_linkless_fs_distinct_payloads():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        dest = os.path.join(root, "artifacts")
        with patch.object(server, "_session_artifacts_dir", dest):
            with patch.object(os, "link", side_effect=OSError(ENOTSUP, "link-less FS")):
                with ThreadPoolExecutor(max_workers=8) as pool:
                    futures = [
                        pool.submit(
                            server.make_pptx,
                            slides=[{"layout": "cover", "title": f"并发专属标题{i}号"}],
                            filename="race",
                        )
                        for i in range(8)
                    ]
                    results = [f.result(timeout=60) for f in futures]
        assert all(r["ok"] for r in results), results
        paths = [r["path"] for r in results]
        assert len(set(paths)) == 8, paths
        for i, path in enumerate(paths):
            assert f"并发专属标题{i}号" in _pptx_text(path), (i, path)
        entries = os.listdir(dest)
        assert len(entries) == 8 and all(e.endswith(".pptx") for e in entries), entries


@case("发布并发: 硬链接文件系统上 8 线程同名并发原子占位互不覆盖")
def test_eight_threads_hardlink_fs_distinct_payloads():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        dest = os.path.join(root, "artifacts")
        with patch.object(server, "_session_artifacts_dir", dest):
            with ThreadPoolExecutor(max_workers=8) as pool:
                futures = [
                    pool.submit(
                        server.make_pptx,
                        slides=[{"layout": "cover", "title": f"硬链接并发标题{i}号"}],
                        filename="hardlink-race",
                    )
                    for i in range(8)
                ]
                results = [f.result(timeout=60) for f in futures]
        assert all(r["ok"] for r in results), results
        paths = [r["path"] for r in results]
        assert len(set(paths)) == 8, paths
        for i, path in enumerate(paths):
            assert f"硬链接并发标题{i}号" in _pptx_text(path), (i, path)
        entries = os.listdir(dest)
        assert len(entries) == 8 and all(e.endswith(".pptx") for e in entries), entries


@case("旗标解析: 等号/空格两种形式与未知参数透传")
def test_parse_session_artifacts_arg_forms():
    parse = server._parse_session_artifacts_arg
    assert parse([]) is None
    assert parse(["--session-artifacts-dir=/abs/path"]) == "/abs/path"
    assert parse(["--session-artifacts-dir", "/abs/path"]) == "/abs/path"
    assert parse(["--foo", "bar", "--session-artifacts-dir=/abs/path", "--baz=1"]) == "/abs/path"
    # 短截断截止线(短于 4 字符不算近似拼写):--s/--se/--ses 静默透传,
    # 宿主的超短旗标不受影响(与 --foo/--baz 透传同口径)。
    assert parse(["--s=/x", "--se=/x", "--ses=/x", "--session-artifacts-dir=/abs/path"]) == "/abs/path"
    assert parse(["--session-artifacts-dir", "/tmp/dir with spaces"]) == "/tmp/dir with spaces"
    assert parse(["--session-artifacts-dir=-leading-dash"]) == "-leading-dash"
    # add_help=False: --help 不劫持、直接透传。
    assert parse(["--help"]) is None


@case("旗标解析: 空串/纯空白值拒绝,裸旗标缺值退出")
def test_parse_session_artifacts_arg_rejects_empty():
    for argv in (
        ["--session-artifacts-dir="],
        ["--session-artifacts-dir=   "],
        ["--session-artifacts-dir", ""],
    ):
        with _assert_raises(ValueError):
            server._parse_session_artifacts_arg(argv)
    try:
        server._parse_session_artifacts_arg(["--session-artifacts-dir"])
    except SystemExit as exc:
        # 退出码契约:启动失败必须正好是 2(下游 #940 生产者按码分派)。
        assert exc.code == 2, "bare flag without a value must exit 2, got %r" % exc.code
    else:
        raise AssertionError("bare --session-artifacts-dir must raise SystemExit(2)")


@case("旗标解析: 缩写/误写旗标快速拒绝,不静默吞掉")
def test_parse_session_artifacts_arg_rejects_abbrev_and_typo():
    # allow_abbrev=False 挡前缀缩写;unknown 扫描拦近似拼写 —— 否则一次生产者
    # 侧的笔误会静默落进 env/默认根。两条路都走 stderr + SystemExit(2)。
    for argv in (
        ["--session-artif=/abs/path"],
        ["--session-artifact-dir=/abs/path"],
        ["--session-artifacts=/abs/path"],
        ["--session-arti=/abs/path"],
        ["--session_artifacts_dir=/abs/path"],
        ["--sessions-artifacts-dir=/abs/path"],
        ["-session-artifacts-dir=/abs/path"],
        ["--SESSION-ARTIFACTS-DIR=/abs/path"],
        ["--sesion-artifacts-dir=/abs/path"],
        # 短截断(--sess/--sessio)此前两条旧规则都拦不住,会被静默吞进
        # env/默认根;≥4 字符的规范名前缀一律拒绝(--session/--session-arti
        # 由前缀列表兜住,一并列出防回归)。
        ["--sess=/x"],
        ["--sessio=/x"],
        ["--session"],
        ["--session-arti=x"],
        # 规则隔离向量:difflib 实测(--sessions: ratio≈0.55<0.6、非规范名前缀;
        # --artifacts-dir/--sesssion-artifacts-dir: ratio≈0.76/0.98≥0.6、不以
        # session* 开头、非规范名前缀)—— 三者各只被一条规则拦截,删掉该规则
        # 时对应向量必须变红、其余向量保持绿。
        ["--sessions=/x"],
        ["--artifacts-dir=/x"],
        ["--sesssion-artifacts-dir=/x"],
    ):
        try:
            server._parse_session_artifacts_arg(argv)
        except SystemExit as exc:
            assert exc.code == 2, "typo flag must exit 2, got %r" % exc.code
        else:
            raise AssertionError("typo/abbrev flag %r must be rejected" % argv)
    # 正确拼写不受影响(= 与空格两种形式仍然都收)。
    assert server._parse_session_artifacts_arg(["--session-artifacts-dir=/abs/path"]) == "/abs/path"
    assert server._parse_session_artifacts_arg(["--session-artifacts-dir", "/abs/path"]) == "/abs/path"
    # 拒绝消息只回显旗标名,不回显值(值可能是用户私有路径)。
    import contextlib
    import io

    for token in ("--sessions=/secret/quiet-value", "--artifacts-dir=/secret/quiet-value"):
        name = token.split("=", 1)[0]
        buf = io.StringIO()
        with contextlib.redirect_stderr(buf):
            try:
                server._parse_session_artifacts_arg([token])
            except SystemExit as exc:
                assert exc.code == 2, (token, exc.code)
            else:
                raise AssertionError("flag %r must be rejected" % token)
        text = buf.getvalue()
        assert "Unknown flag: %s" % name in text, text
        assert "quiet-value" not in text, "拒绝消息不得回显配置值: %r" % text


def _assert_startup_rejected(extra_args, env=None):
    proc = subprocess.Popen(
        [sys.executable, "-B", _SERVER_PATH, *extra_args],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        env=env,
    )
    try:
        # stdin 管道保持不关闭:若 server 进入 MCP stdin 读取循环会挂住超时,
        # 只有启动阶段 fail-fast 才能在超时内直接退出。
        rc = proc.wait(timeout=15)
        # 退出码契约:启动失败必须正好是 2(#940 生产者按码分派)。
        assert rc == 2, "expected fail-fast startup exit code 2, got %r" % rc
        stderr = proc.stderr.read().decode("utf-8", errors="replace")
        assert stderr.strip(), "expected concise startup error on stderr"
        return stderr
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
        for stream in (proc.stdin, proc.stdout, proc.stderr):
            if stream:
                stream.close()


@case("启动校验: 相对路径/空值/重定向目录旗标在读取 stdin 前非零退出")
def test_startup_fail_fast_on_invalid_session_artifacts_dir():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        target = os.path.join(root, "outside")
        os.makedirs(target)
        link_artifacts = os.path.join(root, "sessions", "linked", "artifacts")
        os.makedirs(os.path.dirname(link_artifacts))
        _directory_redirect(link_artifacts, target)
        # rc=2 之外还钉住精确类别文本(#940 生产者按 stderr 类别分派):
        # invalid/空值 → "invalid or relative path",重定向 → "redirected path"。
        for args, category in (
            (["--session-artifacts-dir=relative/bad"], "invalid or relative path"),
            (["--session-artifacts-dir", "relative/bad"], "invalid or relative path"),
            (["--session-artifacts-dir="], "invalid or relative path"),
            (["--session-artifacts-dir=   "], "invalid or relative path"),
            ([f"--session-artifacts-dir={link_artifacts}"], "redirected path"),
        ):
            stderr = _assert_startup_rejected(args)
            assert category in stderr, (args, category, stderr)
            assert target not in stderr, "启动错误不得泄露配置路径: %r" % stderr
            assert link_artifacts not in stderr, "启动错误不得泄露配置路径: %r" % stderr
        # 缩写/误写旗标同样 fail-fast(值本身合法,拒绝只因为旗标拼错;类别是
        # "Unknown flag" 一行,不属于 invalid/redirected 路径类别)。
        for args in (
            [f"--session-artif={target}"],
            [f"--session-artifact-dir={target}"],
            [f"--session_artifacts_dir={target}"],
        ):
            stderr = _assert_startup_rejected(args)
            assert target not in stderr, "启动错误不得泄露配置路径: %r" % stderr
        assert os.listdir(target) == [], "重定向守卫不得在目标目录建产物目录"


@case("启动校验: 文件系统根目录旗标以 invalid 类别拒绝且根目录无新建条目")
def test_startup_rejects_filesystem_root_artifacts_dir():
    # 启动级对称钉(与 in-process fs-root 钉配套):--session-artifacts-dir=/
    # 必须 rc=2 + 精确类别文本 "invalid or relative path",且守卫在 makedirs
    # 之前词法拒绝 —— 根目录不得新增任何条目。删除 session == directory 守卫
    # 的变异下,server 会正常起服务并等 stdin,本测试以超时变红。
    before = set(os.listdir("/"))
    stderr = _assert_startup_rejected(["--session-artifacts-dir=/"])
    assert "invalid or relative path" in stderr, stderr
    assert set(os.listdir("/")) == before, "启动守卫不得改动文件系统根目录"


@case("启动校验: 规则①/③独占误写旗标快速拒绝且不在值处建目录")
def test_startup_rejects_flag_rule_isolated_vectors():
    # 规则隔离启动钉:--sessions(仅规则①:session* 前缀命中;ratio<0.6、
    # 非规范名前缀)与 --artifacts-dir(仅规则③:ratio≥0.6)都必须 rc=2,
    # stderr 只报旗标名,值处与 env 回退根都不得落盘。删除对应规则的变异下,
    # 对应向量会被静默吞进 env/默认根 → 本测试变红。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        env_root = os.path.join(root, "env", "artifacts")
        os.makedirs(env_root)
        value = os.path.join(root, "rule-vector-value")
        env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": env_root}
        for argv in ([f"--sessions={value}"], [f"--artifacts-dir={value}"]):
            stderr = _assert_startup_rejected(argv, env=env)
            assert "Unknown flag: %s" % argv[0].split("=", 1)[0] in stderr, stderr
            assert value not in stderr, "启动错误不得回显配置路径: %r" % stderr
            assert not os.path.lexists(value), "被拒绝旗标的值处不得建目录"
        assert os.listdir(env_root) == [], "被拒绝旗标不得静默落进 env 根"


@case("启动校验: 短截断旗标 --sess 在读 stdin 前快速拒绝且不在值处建目录")
def test_startup_rejects_short_truncation_flag_without_creating_dir():
    # 短截断启动钉:--sess/--sessio 一类截断此前会静默吞进 env 根 —— 现在
    # ≥4 字符的规范名前缀一律 fail-fast(rc=2),stderr 只报旗标名、不回显值,
    # 且值处与 env 回退根都不得落盘。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        env_root = os.path.join(root, "env", "artifacts")
        os.makedirs(env_root)
        sess_value = os.path.join(root, "sess-value")
        env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": env_root}
        for argv in ([f"--sess={sess_value}"], [f"--sessio={sess_value}"]):
            stderr = _assert_startup_rejected(argv, env=env)
            assert "Unknown flag: %s" % argv[0].split("=", 1)[0] in stderr, stderr
            assert sess_value not in stderr, "启动错误不得回显配置路径: %r" % stderr
            assert not os.path.lexists(sess_value), "被拒绝旗标的值处不得建目录"
        assert os.listdir(env_root) == [], "被拒绝旗标不得静默落进 env 根"


@case("启动校验: 父路径是文件时归入 creation failed 类别且不回显路径")
def test_startup_creation_failed_category_for_file_parent():
    # NotADirectoryError/FileExistsError 一类创建失败必须归入 creation failed
    # 类别(不折叠成 invalid),rc=2、stderr 只带类别、不回显配置路径。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        parent = os.path.join(root, "file.txt")
        with open(parent, "wb") as f:
            f.write(b"not a directory")
        stderr = _assert_startup_rejected(
            ["--session-artifacts-dir=%s" % os.path.join(parent, "subdir")]
        )
        assert "creation failed" in stderr, stderr
        assert parent not in stderr, "启动错误不得泄露配置路径: %r" % stderr


@case("启动解析: 带空格路径两种旗标形式均可创建目录并正常提供 MCP 服务")
def test_startup_space_form_path_with_spaces():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        for idx, style in enumerate(("space", "equals")):
            artifacts = os.path.join(root, f"session dir {idx}", "artifacts folder")
            fallback = os.path.join(root, "fallback")
            args = (
                ["--session-artifacts-dir", artifacts]
                if style == "space"
                else [f"--session-artifacts-dir={artifacts}"]
            )
            rc, resp, stderr = _run_mcp_stdio(
                args,
                {"filename": f"space-deck-{idx}", "slides": [{"layout": "cover", "title": "空格路径"}]},
                env={**os.environ, "PINVOU3_SESSION_ARTIFACTS": fallback},
            )
            assert rc == 0, stderr
            payload = json.loads(resp[3]["result"]["content"][0]["text"])
            assert payload["ok"], payload
            expected = os.path.normpath(os.path.join(artifacts, f"space-deck-{idx}.pptx"))
            assert payload["path"] == expected, (payload["path"], expected)
            assert len(Presentation(expected).slides) == 1
            assert not os.path.exists(fallback)
            assert os.listdir(os.path.normpath(artifacts)) == [os.path.basename(expected)]


@case("启动清扫: 与发布解析根一致且旗标覆盖 env 回退根")
def test_startup_sweep_root_matches_publish_root():
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        flag_root = os.path.join(root, "flag", "artifacts")
        env_root = os.path.join(root, "env", "artifacts")
        os.makedirs(flag_root)
        os.makedirs(env_root)
        old = time.time() - 2 * 3600
        flag_stale = os.path.join(flag_root, ".pptx-stale")
        env_stale = os.path.join(env_root, ".pptx-stale")
        for stale in (flag_stale, env_stale):
            os.mkdir(stale)
            os.utime(stale, (old, old))
        env = {**os.environ, "PINVOU3_SESSION_ARTIFACTS": env_root}
        proc = subprocess.run(
            [sys.executable, "-B", _SERVER_PATH, f"--session-artifacts-dir={flag_root}"],
            input=b"", capture_output=True, env=env, timeout=30,
        )
        assert proc.returncode == 0, proc.stderr
        assert not os.path.exists(flag_stale), "旗标根中的超龄 stage 应被启动清扫回收"
        assert os.path.exists(env_stale), "旗标设置时不得清扫 env 回退根"

        proc2 = subprocess.run(
            [sys.executable, "-B", _SERVER_PATH],
            input=b"", capture_output=True, env=env, timeout=30,
        )
        assert proc2.returncode == 0, proc2.stderr
        assert not os.path.exists(env_stale), "无旗标时启动清扫应回收 env 根的超龄 stage"


def _stderr_pin_supported():
    # honest-skip 前提(native runner 打 [SKIP];pytest 捕获流不满足时同样跳过,
    # 计数保持诚实):需要可 reconfigure 的 utf-8 sys.stderr。
    return hasattr(sys.stderr, "reconfigure") and getattr(sys.stderr, "encoding", None) == "utf-8"


@unittest.skipIf(not _stderr_pin_supported(),
                 "requires a reconfigurable utf-8 sys.stderr")
@case("UTF-8 stdio: 重导入后 stderr 保持 backslashreplace,代理转义诊断不炸")
def test_stderr_keeps_backslashreplace_after_fresh_import():
    # 变异钉:reconfigure(encoding="utf-8") 不带 errors 会把 stderr 的 errors
    # 重置为 "strict"(TextIOWrapper 缺省),异常信息里 GBK 解不出的 lone
    # surrogate 路径会把 render() 的缩略图兜底 print 炸成 UnicodeEncodeError,
    # graceful degradation 翻成 -32603。删掉 server 顶部的 errors 参数,本测试
    # 以断言失败/代理写抛错变红。
    fresh_name = _MODULE_NAME + "_stderr_pin"
    spec = importlib.util.spec_from_file_location(fresh_name, _SERVER_PATH)
    module = importlib.util.module_from_spec(spec)
    sys.modules[fresh_name] = module
    try:
        spec.loader.exec_module(module)
        assert sys.stderr.errors == "backslashreplace", sys.stderr.errors
        # lone surrogate 诊断写 stderr 必须降级为转义文本,不得抛:
        sys.stderr.write("缩略图 \udcff\n")
        sys.stderr.flush()
    finally:
        sys.modules.pop(fresh_name, None)


@case("MCP stdio: 敌意 locale 下 UTF-8 强制生效,中文完整往返")
def test_utf8_stdio_is_enforced_cross_platform():
    # 行为孪生(gongwen 同名钉):C locale + 非 UTF-8 的 PYTHONIOENCODING 之下,
    # MCP stdio 必须仍是 UTF-8 JSON-RPC。删掉 server 顶部的 reconfigure 块,
    # 本测试必须以 UnicodeDecodeError/乱码变红。注:该环境下文件系统编码退化为
    # ASCII,故产物文件名保持 ASCII,中文只走 JSON-RPC 与幻灯片正文。
    with tempfile.TemporaryDirectory(dir=_TMP) as root:
        env = {
            **os.environ,
            "PINVOU3_SESSION_ARTIFACTS": root,
            "PYTHONIOENCODING": "gbk",
            "LC_ALL": "C",
            "PYTHONUTF8": "0",
            "PYTHONCOERCECLOCALE": "0",
        }
        rc, resp, stderr = _run_mcp_stdio(
            [],
            {"filename": "utf8-roundtrip",
             "slides": [{"layout": "cover", "title": "中文往返测试"}]},
            env=env,
        )
        assert rc == 0, stderr
        tools = resp[2]["result"]["tools"]
        assert any(t.get("name") == "make_pptx" for t in tools), resp
        assert any("演示文稿" in json.dumps(t, ensure_ascii=False) for t in tools), \
            "tools/list 的中文描述必须在敌意 locale 下原样往返"
        payload = json.loads(resp[3]["result"]["content"][0]["text"])
        assert payload.get("ok") is True, payload
        assert len(Presentation(payload["path"]).slides) == 1
        # stdin 里的中文标题经解码→渲染→落盘→读回后必须原样存活。
        assert "中文往返测试" in _pptx_text(payload["path"]), \
            "中文标题必须在敌意 locale 下完整落盘: %r" % _pptx_text(payload["path"])


@case("默认根: 无旗标无 env 时落进 <home>/.pinvou3 默认产物目录")
def test_default_root_resolves_under_home_when_no_flag_or_env():
    # 默认根解析钉:无旗标、无 PINVOU3_SESSION_ARTIFACTS 时,真实启动路径必须
    # 落进 _default_artifacts_dir() 的计算结果 <home>/.pinvou3/sessions/default/
    # artifacts,且绝不写真实主目录(HOME/USERPROFILE 整体指到临时目录)。
    with tempfile.TemporaryDirectory(dir=_TMP) as home:
        env = {k: v for k, v in os.environ.items() if k != "PINVOU3_SESSION_ARTIFACTS"}
        env["HOME"] = home
        if os.name == "nt":
            env["USERPROFILE"] = home
        rc, resp, stderr = _run_mcp_stdio(
            [],
            {"filename": "default-root-pin", "slides": [{"layout": "cover", "title": "默认根"}]},
            env=env,
        )
        assert rc == 0, stderr
        payload = json.loads(resp[3]["result"]["content"][0]["text"])
        assert payload.get("ok") is True, payload
        expected = os.path.join(
            home, ".pinvou3", "sessions", "default", "artifacts", "default-root-pin.pptx"
        )
        assert payload["path"] == expected, (payload["path"], expected)
        assert len(Presentation(expected).slides) == 1
        # 真实主目录不得被写入。
        assert not os.path.lexists(
            os.path.join(server._default_artifacts_dir(), "default-root-pin.pptx")
        ), "默认根调用不得写真实主目录"


@case("测试框架: @case 在 pytest 环境重抛失败、自带 runner 记录失败")
def test_case_decorator_rethrow_honesty():
    @case("synthetic failure self-check")
    def _synthetic_failure():
        raise AssertionError("synthetic failure")

    import contextlib
    import io

    before = len(_RESULTS)
    try:
        with contextlib.redirect_stdout(io.StringIO()):
            env_with = dict(os.environ, PYTEST_CURRENT_TEST="synthetic (call)")
            with patch.dict(os.environ, env_with, clear=True):
                raised = False
                try:
                    _synthetic_failure()
                except AssertionError:
                    raised = True
                assert raised, "PYTEST_CURRENT_TEST set must re-raise AssertionError to pytest"

            env_without = {k: v for k, v in os.environ.items() if k != "PYTEST_CURRENT_TEST"}
            with patch.dict(os.environ, env_without, clear=True):
                _synthetic_failure()  # must record failure without raising
        assert len(_RESULTS) == before + 2 and all(not ok for _, ok, _ in _RESULTS[before:])
    finally:
        del _RESULTS[before:]


# ── 跑全部 ───────────────────────────────────────────────────────────────
def _main():
    cases = [v for v in list(globals().values()) if callable(v) and getattr(v, "_is_case", False)]
    skipped = 0
    for c in cases:
        # unittest.skip* 的真实跳过:单独计数并打印 [SKIP],不冒充通过
        # (skipIf 包装器被调用会抛 unittest.SkipTest,故先查标记再调用)。
        if getattr(c, "__unittest_skip__", False):
            print("[SKIP] %s -> %s" % (c.__name__, getattr(c, "__unittest_skip_why__", "")))
            skipped += 1
            continue
        c()
    passed = sum(1 for _, ok, _ in _RESULTS if ok)
    total = len(_RESULTS)
    print("\n==== 结果: %d/%d 通过, %d 跳过 ====" % (passed, total, skipped))
    if passed != total:
        for name, ok, msg in _RESULTS:
            if not ok:
                print("  FAIL: %s -> %s" % (name, msg))
        sys.exit(1)
    print("产物输出目录(临时): %s" % _TMP)
    sys.exit(0)


if __name__ == "__main__":
    _main()
