#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""pinvou3 公文写作 MCP server。

工具 make_gongwen —— 结构化公文字段(扁平 string)→ GB/T 9704 .docx(落产物目录);
出件前自带合规校验(_check,有 error 级硬伤则拒绝渲染并带回 issues)。

写作(文种/话术/序号)由 skill 指导模型产出进字段;此 server 只做确定性套版与校验,
一个字不改写内容。渲染细节见同目录 gbt9704_styles.py。
"""
import sys, os, json, re, errno, shutil, stat, tempfile, time, argparse, difflib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import gbt9704_styles  # noqa: E402

# MCP 协议要求 UTF-8 stdio:Windows 默认 GBK,引擎透传的 C/legacy POSIX
# locale 也会让中文 JSON 编解码失败。用 reconfigure 保留 stream 对象(直接
# 替换 TextIOWrapper 会在 pytest capture 回收时抛 "I/O operation on closed
# file");捕获流不支持 reconfigure 时保持原样。stdin/stdout 显式
# errors="strict"(与不传 errors 时的缺省一致,语义不变);stderr 必须显式带上
# errors="backslashreplace"——reconfigure 只传 encoding 会把 errors 重置为
# "strict",而异常信息常带 GBK 解不出的代理转义路径(lone surrogate),诊断
# print 会在 graceful degradation 里抛 UnicodeEncodeError,把可降级的诊断
# 翻成 -32603 internal error。诊断输出必须降级,不能炸 handler。
for _stream, _errors in ((sys.stdin, "strict"), (sys.stdout, "strict"),
                         (sys.stderr, "backslashreplace")):
    try:
        _stream.reconfigure(encoding="utf-8", errors=_errors)
    except (AttributeError, ValueError):
        pass


# ── 工具实现 ────────────────────────────────────────────────────────────────
def _coerce_list(v):
    """正文/附件 可能被模型序列化成 JSON 字符串,解析回 list。"""
    if isinstance(v, str):
        try:
            v = json.loads(v)
        except Exception:
            return []
    return v if isinstance(v, list) else []


# 对外 schema 用英文 key(见 _GONGWEN_SCHEMA),进来后映射回中文内部 key。
# 工具表里若出现唯一中文 key/全角符号的 schema,会污染 Qwen3.6 mtp 的 tool_call
# 格式参照、把别的工具(write_file)采歪成裸文本——这条漂因 warmup 堵不住(预热的是
# KV cache 冷热,改不了工具表内容)。所以 schema 全英文 key,翻译留在这层。
_EN2CN = {
    "doc_type": "文种", "issuer": "发文机关", "doc_number": "发文字号", "title": "标题",
    "recipient": "主送机关", "main_recipient": "主送机关", "body": "正文",
    "signer": "落款机关", "date": "成文日期", "disclosure": "公开方式",
    "print_note": "印发说明", "attachments": "附件",
    "attachment_title": "附件标题", "attachment_body": "附件正文",
    "level": "级别", "text": "文字",
}


def _remap_keys(obj):
    """英文 key → 中文内部 key(递归);中文 key 原样保留(belt:模型若仍产中文也认)。幂等。"""
    if isinstance(obj, dict):
        return {_EN2CN.get(k, k): _remap_keys(v) for k, v in obj.items()}
    if isinstance(obj, list):
        return [_remap_keys(x) for x in obj]
    return obj


def _text_to_blocks(text):
    """正文/主件纯文本(每段一行)→ [{级别,文字}]。级别按行首序号前缀判(与渲染器
       _infer_level 同源,模型不必标),供 _check 层级校验与渲染共用。"""
    blocks = []
    for line in (text or "").replace("\r\n", "\n").replace("\r", "\n").split("\n"):
        line = line.strip()
        if line:
            blocks.append({"级别": gbt9704_styles._infer_level(line, None), "文字": line})
    return blocks


def _body_to_blocks(v):
    """body / 附件正文 统一成 blocks。新契约 = 多行纯文本字符串(扁平字段,无 JSON 转义);
       belt 兼容 list、JSON 字符串数组(模型偶发仍序列化成 array)。"""
    if isinstance(v, list):
        return [_remap_keys(b) for b in v if isinstance(b, dict)]
    if isinstance(v, str):
        if v.lstrip()[:1] == "[":  # 像 JSON 数组
            try:
                arr = json.loads(v)
                if isinstance(arr, list):
                    return [_remap_keys(b) for b in arr if isinstance(b, dict)]
            except Exception:
                pass
        return _text_to_blocks(v)
    return []


def _auto_split_attachment(doc):
    """印发/转发型主件(办法/规定/规划等)规整,两种错位都纠:
       ① 主件塞进 正文 而非 附件 → 拆进 附件,壳话术(承启句)留 正文;
       ② 主件同时塞进 正文 和 附件(模型重复)→ 剥掉 正文里的主件,只留壳话术,
          防双份渲染(真机实测过的坑)。
       锚点 = 正文里第一个『主件起始』block(文字以 一、/第N章 起,或 == 主件名);
       非印发型、正文无主件(纯壳话术)、主件在最前(无壳话术)时不动。
       注:广州印发件标题不加书名号,故主件名按『印发…的通知』提取。"""
    title = (doc.get("标题") or "").strip()
    if "印发" not in title and "转发" not in title:
        return doc
    body = doc.get("正文") or []
    m = re.search(r"(?:印发|转发)《?(.+?)》?的(?:通知|函|意见|批复|报告|命令|公告)", title)
    main_name = m.group(1).strip().strip("《》") if m else None

    def _is_main_start(b):
        # 纯看文字前缀(不信模型标的 级别,它常打错):一、/第N章 是法规体例起始;或独立主件名行
        t = (b.get("文字") or "").strip().strip("《》")
        return (bool(re.match(r"^[一二三四五六七八九十]+、", t))
                or bool(re.match(r"^第[一二三四五六七八九十百]+[章节]", t))
                or (main_name and t == main_name))

    cut = next((i for i, b in enumerate(body) if _is_main_start(b)), None)
    if cut:  # cut>0:前面是壳话术,cut 起是混入/待拆的主件(cut=0/None 不动)
        shell, main_blocks = body[:cut], body[cut:]
        doc["正文"] = shell
        if not doc.get("附件"):
            # 主件只在正文 → 拆进附件(首块若就是主件标题,提为附件标题不重复)
            first = (main_blocks[0].get("文字") or "").strip().strip("《》") if main_blocks else ""
            if main_name and first == main_name:
                doc["附件"] = [{"标题": main_name, "正文": main_blocks[1:]}]
            else:
                doc["附件"] = [{"标题": main_name or first, "正文": main_blocks}]
        # else: 附件已有主件 → 正文剥离的主件直接丢弃(去重)

    # 附件内再去一层重:附件正文首块若与附件标题同名(模型常多写一行标题),删掉
    for a in (doc.get("附件") or []):
        ab = a.get("正文") or []
        at = (a.get("标题") or "").strip().strip("《》")
        if ab and (ab[0].get("文字") or "").strip().strip("《》") == at:
            a["正文"] = ab[1:]
    return doc


def _normalize_doc(filename, fields):
    """统一取出公文 dict(中文内部 key)。兼容:
       ① 扁平 string 字段(匹配 inputSchema,模型默认这么调:doc_type=…、body='多行纯文本'、
          attachment_title/attachment_body=印发主件);
       ② 整体裹进 gongwen=（dict 或 JSON 字符串）——belt 兼容。
       body / 附件正文 = 多行纯文本(新契约),也兼容 list / JSON 字符串数组(belt)。"""
    if list(fields.keys()) == ["gongwen"]:
        doc = fields["gongwen"]
        if isinstance(doc, str):
            doc = json.loads(doc)
    else:
        doc = dict(fields)
    if not isinstance(doc, dict):
        raise ValueError("公文参数必须是对象")
    doc = _remap_keys(doc)  # 英文 key → 中文
    doc["正文"] = _body_to_blocks(doc.get("正文"))
    # 附件:优先 belt 的数组;否则用扁平 附件标题/附件正文 组装单主件
    atts = []
    for a in _coerce_list(doc.get("附件")):
        a = _remap_keys(a) if isinstance(a, dict) else a
        if isinstance(a, dict):
            a["正文"] = _body_to_blocks(a.get("正文"))
            atts.append(a)
    if not atts:
        at = doc.get("附件标题")
        at = at.strip() if isinstance(at, str) else ""
        blocks = _body_to_blocks(doc.get("附件正文"))
        if at or blocks:
            atts = [{"标题": at, "正文": blocks}]
    doc["附件"] = atts
    return _auto_split_attachment(doc)


def _sanitize_filename(name):
    name = (name or "公文").strip() or "公文"
    return re.sub(r'[\\/:*?"<>|\r\n]+', "_", name)[:80]


# DELIBERATE DUPLICATION: gongwen and pptx ship as self-contained packages
# (mcp_catalog.rs extracts a per-file list for each package; no shared import
# across packages), so the session-artifacts staging/publish/sweep machinery is
# intentionally duplicated — every guard/security fix must be applied to BOTH
# copies (pptx/server.py). Suffix styles intentionally differ per server's
# pre-PR convention: gongwen 标题 (2).ext, pptx 名(1).ext.
# 对抗性占用上限:每个候选名都被永久占据(如攻击者铺满 base (2..N).ext)时,
# 后缀步进只烧 CPU、终止性无保证 —— 到顶抛 OSError 交由 make_gongwen 的
# try/except 转成错误 dict,优雅失败而非无限空转。
_PUBLISH_CLAIM_MAX_SUFFIX_STEPS = 10000


def _publish_claim(pending, directory, base, ext=".docx"):
    """把隐藏 stage 里的 pending 发布成 directory 下第一个空位的可见名(绝不覆盖)。

    按 `base + ext`、`base (2)ext`… 顺序用 os.link 原子占位:EEXIST(含悬空符号链接)
    换下一个空位。硬链接不可用或其它 OSError(EPERM/EACCES/EXDEV/ENOTSUP)时,退回
    O_CREAT|O_EXCL 独占创建候选名,而非原子硬链接发布 —— 并发读者在拷贝期间可能短暂
    看到文件增长,但绝不覆盖已有文件或悬空符号链接,并发发布者也不会抢到同名。Windows
    CreateFile(CREATE_NEW) 会跟随悬空符号链接创建其目标(CPython #160446),故 fallback
    先用 lexists 预检、并在 open 后 lstat 确认是普通文件再拷贝。os.open 的非 EEXIST
    错误(如目录无写权限)直接抛出,不空转。fallback 完整拷贝后删除 pending(半成品失败
    时同样删除已占用的 out);调用方清理 stage 目录容忍 pending 已删。已知取舍:
    无硬链接文件系统上拷贝中途被 SIGKILL/OOM 杀死,可能在已占用的可见名下留下半个
    文件(绝不覆盖任何已有文件;下一次发布会取下一个后缀)。"""
    n = 1
    while True:
        # 后缀号 n 已尝试 n 个候选(n=1 起步):n=CAP+1 时恰好试满 CAP 个候选。
        if n > _PUBLISH_CLAIM_MAX_SUFFIX_STEPS:
            raise OSError(
                errno.EEXIST,
                "no free artifact name after %d candidates" % _PUBLISH_CLAIM_MAX_SUFFIX_STEPS,
            )
        out = (os.path.join(directory, base + ext) if n == 1
               else os.path.join(directory, "%s (%d)%s" % (base, n, ext)))
        n += 1
        try:
            os.link(pending, out)
            return out
        except FileExistsError:
            continue
        except OSError:
            pass
        if os.path.lexists(out):
            continue
        try:
            fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o666)
        except FileExistsError:
            continue
        fd_owned = True
        try:
            entry = os.lstat(out)
            if (stat.S_ISLNK(entry.st_mode)
                    or getattr(entry, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
                    or not stat.S_ISREG(entry.st_mode)):
                # Race: a link/reparse point appeared after the lexists preflight.
                os.close(fd)
                fd_owned = False
                continue
            handle = os.fdopen(fd, "wb")
            fd_owned = False
            with handle:
                with open(pending, "rb") as source:
                    shutil.copyfileobj(source, handle)
        except BaseException:
            if fd_owned:
                try:
                    os.close(fd)
                except OSError:
                    pass
            try:
                os.unlink(out)
            except OSError:
                pass
            raise
        try:
            os.unlink(pending)
        except OSError:
            # Tolerate every OSError, not just FileNotFoundError: the caller's
            # TemporaryDirectory cleanup removes the stage anyway, and a
            # transient AV/indexer lock on the fresh file must not flip a
            # completed publish into a reported failure.
            pass
        return out


_session_artifacts_dir = None


class _SessionArtifactsInvalidError(OSError):
    """Configured artifacts path is relative/malformed (path is never echoed)."""


class _SessionArtifactsRedirectError(OSError):
    """Session/artifacts directory is a symlink/junction redirect."""


def _prepare_session_artifacts_dir(directory):
    # 先词法归一再守卫:尾随分隔符/「.」后缀会被 dirname 剥掉、并让 os.lstat
    # 解析(跟随)末组件 —— 符号链接重定向会因此绕过下面的检查。normpath 不
    # 解析符号链接,恰好让 lstat 看到末组件本体;普通路径归一后不变。返回归一后的目录。
    directory = os.path.normpath(directory)
    if not os.path.isabs(directory):
        raise _SessionArtifactsInvalidError("Invalid session output directory")
    if os.name == "nt" and not os.path.splitdrive(directory)[0]:
        raise _SessionArtifactsInvalidError("Invalid session output directory")
    session = os.path.dirname(directory)
    if session == directory:
        raise _SessionArtifactsInvalidError("Invalid session output directory")
    # 会话根之上允许重定位;会话目录与产物目录本体不得是符号链接/重解析点。
    for path in (session, directory):
        os.makedirs(path, exist_ok=True)
        metadata = os.lstat(path)
        if not stat.S_ISDIR(metadata.st_mode) or (
            getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        ):
            raise _SessionArtifactsRedirectError("Redirected session output directory")
    return directory


def _session_artifacts_root():
    """启动清扫与发布共用的唯一解析根:显式 --session-artifacts-dir 优先,
    未给旗标时用 PINVOU3_SESSION_ARTIFACTS,再缺省 ~/.pinvou3 默认会话产物目录。"""
    if _session_artifacts_dir is not None:
        return _session_artifacts_dir
    default = os.path.join(os.path.expanduser("~"), ".pinvou3", "sessions", "default", "artifacts")
    return os.environ.get("PINVOU3_SESSION_ARTIFACTS") or default


def _artifacts_dir():
    return _prepare_session_artifacts_dir(_session_artifacts_root())


def _looks_like_session_artifacts_flag(token):
    """判定是否为本旗标的缩写/近似拼写(应 fail-fast 拒绝)。

    精确规则,作用于旗标名(`=` 前文本,小写、去前导连字符、`_` 归一为 `-`):
      ① 以 session/sessions/sesion 之一为前缀;或
      ② 是规范名 session-artifacts-dir 的前缀且长度 ≥ 4 —— 短于 4
         (--s/--se/--ses)是文档化截止线,不算近似拼写、静默放行;或
      ③ 与规范名的 difflib 相似度 ≥ 0.6。
    """
    if not token.startswith("-") or token in ("-", "--"):
        return False
    name = token.split("=", 1)[0].lstrip("-").lower().replace("_", "-")
    if not name:
        return False
    if name.startswith(("session", "sessions", "sesion")):
        return True
    if len(name) >= 4 and "session-artifacts-dir".startswith(name):
        # 短截断(--sess/--sessio/--session-arti 一类)此前两条规则都拦不住,
        # 会被静默吞进 env/默认根;规范名前缀规则把它们(含中段前缀)一并拦下。
        return True
    return difflib.SequenceMatcher(None, name, "session-artifacts-dir").ratio() >= 0.6


def _parse_session_artifacts_arg(argv):
    """解析 --session-artifacts-dir(未提供返回 None)。

    同时接受 `--session-artifacts-dir=/abs/dir` 与 `--session-artifacts-dir /abs/dir`;
    值以 `-` 开头时须用 `=` 形式(argparse 在空格形式会把 `-` 开头的值当选项)。
    parse_known_args 放行未知参数,但本旗标的缩写与近似拼写必须 fail-fast(stderr
    一行 + SystemExit(2)),而不是被静默吞掉后把产物写进 env/默认根:allow_abbrev
    已关闭,残余参数里的 token 命中 _looks_like_session_artifacts_flag(session*/
    sesion 前缀、规范名 ≥4 字符前缀、相似度 ≥0.6)即拒绝。空串/纯空白值抛
    ValueError,缺值由 argparse 以 SystemExit(2) 退出;add_help=False 保证不劫持
    宿主 --help。
    """
    parser = argparse.ArgumentParser(prog="pinvou3-gongwen", add_help=False,
                                     allow_abbrev=False)
    parser.add_argument("--session-artifacts-dir", default=None)
    args, unknown = parser.parse_known_args(argv)
    for token in unknown:
        # allow_abbrev=False 已挡掉前缀缩写;这里再拦近似拼写。拼写正确的旗标
        # 会被解析器识别,不会落入 unknown。
        if _looks_like_session_artifacts_flag(token):
            print("Unknown flag: %s (expected --session-artifacts-dir)"
                  % token.split("=", 1)[0], file=sys.stderr)
            raise SystemExit(2)
    value = args.session_artifacts_dir
    if value is not None and not value.strip():
        raise ValueError("--session-artifacts-dir must be a non-empty path")
    return value


# 崩溃残留:进程被 SIGKILL/OOM 杀死时,隐藏的 .gongwen-* stage 目录会永远留在产物目录里
# (会话 inventory 按隐藏名约定跳过它们,增长不可见)。启动时清扫 mtime 早于 1 小时的
# 前缀目录:活跃渲染只持续数秒到数分钟,并发进程刚建的 stage 不会被误删。清扫全程
# 忽略失败,绝不阻塞服务启动;只删本工具前缀的目录,不跟随符号链接(与 pptx 同口径)。
_STAGE_DIR_PREFIX = ".gongwen-"
_STAGE_DIR_MAX_AGE_SECONDS = 3600


# DELIBERATE DUPLICATION: same rationale as _publish_claim above — gongwen and
# pptx are self-contained packages, so this sweep is duplicated on purpose;
# sync every guard/security fix to pptx/server.py (the stage prefix and suffix
# styles stay per-server by design).
def _sweep_stale_stage_dirs(artifacts_root, now=None):
    now = time.time() if now is None else now
    # 先验证根,再清扫:符号链接的产物根会让扫描落进本会话并不拥有的真实目录
    # (链接 TARGET),把别人的 stage 残留当成自己的删掉;相对路径则依赖未经
    # 验证的启动 cwd(发布侧守卫同样拒绝相对会话目录)。逐项用 lstat 检查
    # dirname 与根本体(与发布守卫同口径:会话根之上的重定位仍放行);祖先
    # 组件里的符号链接(macOS /var → /private/var)解析后就是发布用的同一
    # 目录,不受影响。验证不过就放弃清扫(清扫只是机会性回收)。
    root = os.path.normpath(artifacts_root)
    if not os.path.isabs(root):
        return
    if os.path.dirname(root) == root:
        # 与发布守卫同口径拒绝文件系统根("/"、「C:\」、UNC 根):发布侧已把根
        # 判为无效会话目录,清扫侧若仍扫描根目录就不对称了 —— 整体跳过。
        return
    for path in (os.path.dirname(root), root):
        try:
            metadata = os.lstat(path)
        except OSError:
            return
        if not stat.S_ISDIR(metadata.st_mode) or (
            getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
        ):
            return
    try:
        entries = list(os.scandir(root))
    except OSError:
        return
    for entry in entries:
        if not entry.name.startswith(_STAGE_DIR_PREFIX):
            continue
        try:
            if not entry.is_dir(follow_symlinks=False):
                continue
            st = entry.stat(follow_symlinks=False)  # DirEntry 缓存 lstat
            if now - st.st_mtime < _STAGE_DIR_MAX_AGE_SECONDS:
                continue
            # rmtree 只拒绝符号链接(os.path.islink);Windows junction 不是 symlink
            # (3.8 起 islink 对 junction 返回 False),却是 reparse point —— junction
            # 能通过 is_dir(follow_symlinks=False),rmtree 却会直接删穿 junction 的
            # TARGET。发布守卫用同一 reparse-bit 判据拒绝 junction 目录,删除前必须
            # 同口径跳过:被植入的 ".gongwen-old" junction 只能跳过,绝不能跟进。
            # Posix 上符号链接已被 is_dir(follow_symlinks=False) 排除,此检查惰性。
            if getattr(st, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                continue  # never rmtree through a junction/reparse point
            shutil.rmtree(entry.path, ignore_errors=True)
        except OSError:
            continue


def _check(d):
    """立账核账(对账不评论):逐条查规范。返回 {ok, issues:[{level,msg}]}。"""
    issues = []
    err = lambda m: issues.append({"level": "error", "msg": m})
    warn = lambda m: issues.append({"level": "warn", "msg": m})

    wenzhong = (d.get("文种") or "").strip()
    title = (d.get("标题") or "").strip()
    fwzh = (d.get("发文字号") or "").strip()
    zhusong = (d.get("主送机关") or "").strip()
    body = d.get("正文") or []
    riqi = (d.get("成文日期") or "").strip()
    fwjg = (d.get("发文机关") or "").strip()
    luokuan = (d.get("落款机关") or fwjg or "").strip()

    if not wenzhong:
        err("缺『文种』(通知/意见/请示/报告/函/批复…)")
    if not title:
        err("缺『标题』")
    else:
        # 标题应 = 发文机关 + 关于 + 事由 + 文种,且文种与标题结尾一致
        if wenzhong and not title.endswith(wenzhong):
            warn("标题结尾『%s』与文种『%s』不一致" % (title[-3:], wenzhong))
        if "关于" not in title:
            warn("标题缺『关于…的』结构")
        if title.count("，") or title.count("。") or title.count("、"):
            warn("标题含逗号/句号/顿号等标点(公文标题除书名号外不用标点)")
    # 发文字号后缀性质。序号留 X/N 占位是起草纪律的合法状态(序号由发文机关登记后赋予),
    # 放行不报;只对真正的格式错误(缺〔〕、序号非数字非占位)报 warn。
    if not fwzh:
        warn("缺『发文字号』")
    elif not re.search(r"〔\d{4}〕(\d+|[XxNn×])号$", fwzh):
        warn("发文字号格式异常,应形如『穗府办规〔2026〕12号』(序号待编可留 X)")
    if not zhusong:
        err("缺『主送机关』")
    if not body:
        err("『正文』为空")
    # 印发主件型(标题印发《X办法/规定…》)只传了壳话术、主件章条既没进 body 也没进附件 → 空壳。
    # P0(正文为空)拦不住(承启句让 body 非空);判据=正文无任何章节序号结构(第N章/第N条/一、/（一）)。
    elif re.search(r"印发《.+?(办法|规定|规划|方案|细则|条例|意见)》", title) and not d.get("附件"):
        _struct = re.compile(r"^\s*(第[一二三四五六七八九十百]+[章条]|[一二三四五六七八九十]+、|（[一二三四五六七八九十]+）)")
        if not any(_struct.match(b.get("文字") or "") for b in body):
            err("印发《…》型缺主件正文:办法/规定主件未传入(疑似只写进了对话、未进 attachment_body);"
                "把主件章条写进 attachment_title/attachment_body 重新出件")
    # 层级序号校验:出现的级别是否按 一、→（一）→1. 顺序、不跳级
    seen = [b.get("级别") for b in body if b.get("级别")]
    order = {"一级": 1, "二级": 2, "三级": 3, "四级": 4, "正文": 0}
    last = 0
    for lv in seen:
        n = order.get(lv, 0)
        if n and n > last + 1 and last != 0:
            warn("层级序号疑似跳级:%s 之前未见上一级" % lv)
        if n:
            last = n
    # 成文日期:阿拉伯数字 X年X月X日,无占位
    if not riqi:
        err("缺『成文日期』")
    elif not re.match(r"^\d{4}年\d{1,2}月\d{1,2}日$", riqi):
        warn("成文日期应为阿拉伯数字『2026年5月28日』式,且不留占位(当前:%s)" % riqi)
    if not luokuan:
        warn("缺『落款机关』(且无发文机关可兜底)")
    elif fwjg and luokuan != fwjg and title and not title.startswith(luokuan):
        warn("落款机关与标题/发文机关不一致")
    # 承启句:仅印发/转发型(标题含『印发』『转发』)才需『经…同意，现印发给你们』。
    # 自行制发的意见/通知本不需承启句,过去对所有意见/通知误报,反诱导模型乱塞。
    bodytext = "".join(b.get("文字", "") for b in body)
    if ("印发" in title or "转发" in title) and "同意" not in bodytext:
        warn("印发/转发型正文未见承启句『经…同意，现印发给你们…』(置于正文首段)")

    ok = not any(i["level"] == "error" for i in issues)
    return {"ok": ok, "issues": issues, "checked": True}


def make_gongwen(filename=None, **fields):
    """结构化公文字段 → GB/T 9704 .docx。字段平铺(见 inputSchema)。返回 {ok, path, validate}。"""
    try:
        d = _normalize_doc(filename, fields)
    except Exception as e:
        return {"ok": False, "error": "公文参数无法解析:%s。字段见 inputSchema。" % e}

    # 立账核账:有 error 级硬伤(正文为空/缺文种·标题·主送·成文日期)→ 拒绝渲染,
    # 把 issues 带回逼模型补好 JSON 再出件,杜绝空壳废件被 present_artifact 当成品。
    # warn 级(字号格式/标题标点/承启句等)不阻断,照常渲染并随结果带回提示。
    v = _check(d)
    if not v["ok"]:
        return {"ok": False, "blocked_by_validate": True, "issues": v["issues"],
                "hint": "存在 error 级硬伤,未渲染。请按 issues 补全字段后重调 make_gongwen。"}

    fname = _sanitize_filename(filename or d.get("标题") or "公文")
    if fname.startswith((".", "~$")):
        # Session inventories skip hidden files and office lock files.
        fname = "公文-" + fname
    try:
        directory = _artifacts_dir()
    except (ValueError, OSError) as e:
        # Structured exception types never echo the configured path.
        if isinstance(e, _SessionArtifactsRedirectError):
            return {"ok": False,
                    "error": "配置的会话产物目录是符号链接/junction 重定向，已拒绝写入。"}
        if isinstance(e, (_SessionArtifactsInvalidError, ValueError)):
            return {"ok": False, "error": "已配置的会话产物目录路径无效（必须是绝对路径且不能是文件系统根目录）。"}
        return {"ok": False, "error": "无法创建已配置的公文产物目录。"}
    try:
        # Publish into the resolved root shared with the startup sweep, whether
        # set via flag or PINVOU3_SESSION_ARTIFACTS. A stage-cleanup failure
        # after publishing must not flip an already published document into a
        # reported failure and a colliding retry.
        published = False
        try:
            with tempfile.TemporaryDirectory(prefix=".gongwen-", dir=directory) as stage:
                pending = os.path.join(stage, "document.docx")
                gbt9704_styles.render_gongwen(d, pending)
                out = _publish_claim(pending, directory, fname)
                published = True
        except Exception:
            if not published:
                raise
    except Exception as e:
        return {"ok": False, "error": "套版渲染失败:%s" % e}
    return {"ok": True, "path": out, "文种": d.get("文种"), "validate": v,
            "hint": ".docx 是二进制成品;改内容请改 JSON 重调 make_gongwen,勿用 read_file/edit_file。"
                    "拿 path 调 present_artifact 上卡即可。"}


# ── 工具定义 ────────────────────────────────────────────────────────────────
# 工具表 schema = 一组扁平 string 字段。两条真机教训叠出来的形状:
#   ① 嵌套 array-of-object(body/attachments) 会污染 Qwen3.6 mtp 的 tool_call 格式参照,把别的
#      工具(write_file/web_search)采歪成裸文本 → 故不用嵌套(对比不漂的 pptx 全扁平 string)。
#   ② 把整份公文 JSON 当单个 string 参数传,模型要做"双层 JSON 转义"(外层 tool_call + 内层公文
#      JSON),长文档(5000+字符)必在某处转义错 → 故不塞 JSON 字符串。
# 解:顶层全扁平 string 字段,function-calling 单独编码每个、保证合法;body/附件正文是"多行纯文本"
# (模型当普通写作输出,级别由渲染器按行首序号前缀自动判,无需标级别、无需任何 JSON 转义)。
_BODY_DESC = (
    "正文,多行纯文本、一段一行(非 JSON)。按公文序号逐段写,渲染器按行首前缀自动套版:"
    "一、=一级、(一)=二级、1.=三级、无前缀段=正文。换行分段。"
)
_ATT_DESC = (
    "印发型主件(办法/规定)正文,多行纯文本、法规体例,无则留空。"
    "渲染器按前缀套版:第一章=居中章标题、第一条=正文条文。"
)
_GONGWEN_SCHEMA = {
    "type": "object",
    "properties": {
        "doc_type": {"type": "string", "description": "文种:通知/意见/请示/报告/函/批复"},
        "issuer": {"type": "string", "description": "发文机关,如 广州市人民政府办公厅(红头与落款兜底)"},
        "doc_number": {"type": "string", "description": "发文字号,如 穗府办规〔2026〕X号(序号待编可留 X)"},
        "title": {"type": "string", "description": "标题=发文机关+关于+事由+文种;印发型含《主件名》;除书名号外不用标点"},
        "recipient": {"type": "string", "description": "主送机关,如 各区人民政府、市政府各部门、各直属机构"},
        "body": {"type": "string", "description": _BODY_DESC},
        "signer": {"type": "string", "description": "落款机关,缺省=发文机关"},
        "date": {"type": "string", "description": "成文日期,阿拉伯数字如 2026年5月28日;不留占位"},
        "disclosure": {"type": "string", "description": "公开方式,缺省 主动公开"},
        "print_note": {"type": "string", "description": "印发说明,可空"},
        "attachment_title": {"type": "string", "description": "印发型主件标题(办法/规定…),不带书名号;无主件留空"},
        "attachment_body": {"type": "string", "description": _ATT_DESC},
    },
    "required": ["doc_type", "title", "recipient", "body", "date"],
}

# 只暴露 make_gongwen 一个工具:validate 冗余(make 出件前自带同一个 _check、blocked_by_validate
# 拦 error),单列只会把整份 12 字段 schema 在工具表里塞第二遍、加重 mtp 残留毒,故去掉。
TOOL_DEFS = [
    {
        "name": "make_gongwen",
        "description": "把公文字段渲染成 GB/T 9704 合规 .docx,返回含 path(出件前自带合规校验);随后直接用该 path 调 present_artifact 上卡,勿自己 ls/find。",
        "inputSchema": _GONGWEN_SCHEMA,
    },
]
DISPATCH = {"make_gongwen": make_gongwen}


# ── MCP stdio JSON-RPC(套 pptx server 范式)────────────────────────────────
def _send(msg):
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _result(req_id, result):
    _send({"jsonrpc": "2.0", "id": req_id, "result": result})


def _error(req_id, code, message):
    _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": code, "message": message}})


def _handle(msg):
    method = msg.get("method")
    req_id = msg.get("id")
    if req_id is None:
        return
    if method == "initialize":
        _result(req_id, {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "pinvou3-gongwen", "version": "1.0.0"},
        })
    elif method == "tools/list":
        _result(req_id, {"tools": TOOL_DEFS})
    elif method == "tools/call":
        params = msg.get("params") or {}
        name = params.get("name")
        fn = DISPATCH.get(name)
        if fn is None:
            _error(req_id, -32601, "unknown tool: %s" % name)
            return
        args = params.get("arguments") or {}
        result = fn(**args)
        _result(req_id, {"content": [{"type": "text", "text": json.dumps(result, ensure_ascii=False)}]})
    else:
        _error(req_id, -32601, "method not found: %s" % method)


def main():
    global _session_artifacts_dir
    try:
        requested = _parse_session_artifacts_arg(sys.argv[1:])
        if requested is not None:
            _session_artifacts_dir = _prepare_session_artifacts_dir(requested)
    except (ValueError, OSError) as exc:
        if isinstance(exc, _SessionArtifactsRedirectError):
            reason = "redirected path"
        elif isinstance(exc, (_SessionArtifactsInvalidError, ValueError)):
            reason = "invalid or relative path"
        else:
            reason = "creation failed"
        print("Invalid session artifacts directory: %s" % reason, file=sys.stderr)
        raise SystemExit(2)
    # 清扫与发布共用的解析根(旗标覆盖环境变量)。
    _sweep_stale_stage_dirs(_session_artifacts_root())
    for line in sys.stdin:
        line = line.lstrip("﻿").strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception:
            continue
        try:
            _handle(msg)
        except Exception as e:
            rid = msg.get("id") if isinstance(msg, dict) else None
            if rid is not None:
                _error(rid, -32603, "internal error: %s" % e)


if __name__ == "__main__":
    main()
