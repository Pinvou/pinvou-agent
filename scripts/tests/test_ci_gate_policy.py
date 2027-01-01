import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from fnmatch import fnmatchcase
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
PR_WORKFLOW = ROOT / ".github/workflows/pr-check.yml"
RELEASE_WORKFLOW = ROOT / ".github/workflows/release-packages.yml"
REQUIRED_WORKFLOWS = (
    ROOT / ".github/workflows/dco.yml",
    ROOT / ".github/workflows/secret-scan.yml",
    ROOT / ".github/workflows/dependency-review.yml",
    PR_WORKFLOW,
)
PUBLIC_SUBMODULE_VERIFIER = ROOT / "scripts/verify-public-submodule.sh"


def _extract_quoted_paths(block):
    """提取 YAML 块中 `- 'path'` / `- "path"` 形式的路径条目(保持文本序)。

    Round-40 review M4: 单引号形式之外还要认双引号形式——一条
    `- "pinvou-cli/**"` 若对提取器不可见,下面所有基于提取结果的 pin
    (存在性、死条目、成员、workflow 排除)都会被同一条目绕过。

    Round-41 review M8: 条目行尾的同列注释不再制造盲区——
    `- '!pinvou-cli/**' # trim scope` 对 dorny 是一条排除项,旧提取器
    (要求行以引号收尾)却看不见它。引号内出现的 `#` 属于路径本身
    (YAML 规范:注释以引号后的 `#` 开始),因此先取引号闭包、再剥其后的
    注释。闭包按引号配对(`[^']*` / `[^"]*`):贪婪闭包 `(.*)` 会把行尾
    注释里的引号一并吞进路径(`# was 'old/path'` 解析出一条 dorny 根本
    看不见的垃圾条目)。凡是引用形式的条目行(`- '…'` / `- "…"` 开头)
    却匹配不上引号闭包正则的,一律视为未识别形状直接让断言红掉——那
    正是"提取器看不见 → 下方全部 pin 可被同一条目绕过"的形状。

    Round-51 review: fail-closed 覆盖所有列表条目形状的行(可选空格 +
    `- ` 开头)。折叠标量(`- >-` + 缩进文本)与裸词条目(`- pinvou-cli/**`)
    对 dorny 都是真实的过滤条目(dorny 会把块重新按 YAML 解析),旧提取器
    却静默忽略——一条隐藏的 `!pinvou-cli/**` 排除即可静默跳过全部 CLI 腿。
    这类行一律让断言红掉。曾经的 `tight=False` 逃生门没有生产调用方,
    已删除:调用方必须先把 `- name:`、`- uses:` 等作业步骤行排除在切片
    之外,而不是让提取器吞掉未识别的条目行。
    """
    paths = []
    unrecognized = []
    for line in block.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        match = re.match(r"""^- ('([^']*)'|"([^"]*)")(?:\s+#.*)?$""", stripped)
        if match:
            paths.append(match.group(2) if match.group(2) is not None else match.group(3))
        elif stripped.startswith("- "):
            unrecognized.append(stripped)
    if unrecognized:
        raise AssertionError(
            "unrecognized path-filter entry(ies); the extractor cannot "
            "parse them, so every extractor-based pin below would be bypassable "
            "by the same entry — fix the quoting or move prose to a comment "
            "line: " + "; ".join(unrecognized)
        )
    return paths


def _without_yaml_comments(block):
    return "\n".join(
        line for line in block.splitlines() if not line.lstrip().startswith("#")
    )


def _without_inline_comments(block):
    """整行与行尾 `#` 注释都剥掉(引号内的 `#` 保留)。

    Round-4 review R3 of PR #745: `_without_yaml_comments` 只剥整行注释,
    一个从 node --test 列表里删掉、却仍被某条活行行尾注提及的套件
    (`... a.test.mjs # still runs b.test.mjs`)能让成员/全集 pin 继续假绿。
    剥掉行尾注释后,注释里的路径进不了任何提取结果;良性尾注只是被剥掉,
    不会造成假红。
    """
    stripped_lines = []
    for line in block.splitlines():
        if line.lstrip().startswith("#"):
            continue
        quote = None
        cut = len(line)
        for index, char in enumerate(line):
            if quote is not None:
                if char == quote:
                    quote = None
            elif char in ("'", '"'):
                quote = char
            elif char == "#" and index > 0 and line[index - 1] in (" ", "\t"):
                cut = index
                break
        stripped_lines.append(line[:cut].rstrip())
    return "\n".join(stripped_lines)


_RUST_MIN_STACK_ASSIGNMENT = re.compile(
    r"""(?mx)
    (?:
        ^[ \t]*(?:-[ \t]+)?(?:export[ \t]+)?['"]?RUST_MIN_STACK['"]?[ \t]*[:=]
      | [\{,][ \t]*['"]?RUST_MIN_STACK['"]?[ \t]*:
      | (?:^|[\s;&|])(?:export[ \t]+)?['"]?RUST_MIN_STACK['"]?[ \t]*=
    )
    """
)


def _rust_min_stack_assignments(block):
    """Return active RUST_MIN_STACK key/assignment lines in a YAML block.

    Comments are stripped first so explanatory workflow comments are not
    mistaken for active env settings. Covers block-mapping keys (bare or
    quoted), flow-mapping keys, and shell assignment lines.
    """
    active = _without_inline_comments(block)
    return [
        line.strip()
        for line in active.splitlines()
        if _RUST_MIN_STACK_ASSIGNMENT.search(line)
    ]


def _is_covered_by_trigger(entry, trigger_paths):
    """entry 被 trigger path 覆盖:完全相同,或 trigger 是其上层 `/**` 目录 glob。

    与 dorny/paths-filter 的 some-with-excludes 语义对齐:至少一条正向
    pattern 命中,且没有任何 `!` 排除条目命中(排除优先于命中)。忽略
    排除条目会让路由锁在 filter 组新增排除时仍虚报覆盖(fail-open)。
    """

    def _matches(pattern):
        return entry == pattern or (
            pattern.endswith("/**") and entry.startswith(pattern[:-2])
        )

    if not any(_matches(p) for p in trigger_paths if not p.startswith("!")):
        return False
    excludes = [p[1:] for p in trigger_paths if p.startswith("!")]
    return not any(_matches(p) for p in excludes)


def _extract_contract_read_targets(contract_test):
    """从 multiagent_plan_normalize.test.mjs 源码派生全部 src-tauri 读取目标。

    `read('src-tauri', ...)` 产出单文件目标,`path.join(here, '..', 'src-tauri',
    ...)` 产出 readdirSync 整目录拼接的 `/**` 目标。单引号与双引号形式都被
    接受:此前正则只匹配单引号,双引号的 `read("src-tauri", ...)` 会整体绕过
    路由锁(fail-open,经变异验证)。
    """
    targets = []
    for args in re.findall(
        r"read\(['\"]src-tauri['\"],\s*([^)]*)\)", contract_test
    ):
        parts = re.findall(r"['\"]([^'\"]*)['\"]", args)
        if not parts:
            raise AssertionError(f"无法解析的契约测试 read 目标: {args}")
        targets.append("pinvou3-app/src-tauri/" + "/".join(parts))
    for args in re.findall(
        r"path\.join\(here, ['\"]\.\.['\"], ['\"]src-tauri['\"],\s*([^)]*)\)",
        contract_test,
    ):
        parts = re.findall(r"['\"]([^'\"]*)['\"]", args)
        targets.append("pinvou3-app/src-tauri/" + "/".join(parts) + "/**")
    return targets


def _extract_consent_marker_read_targets(consent_test):
    """从 consent_marker_frontend.test.mjs 源码派生全部 src-tauri 读取目标。

    该测试的读取形态与 multiagent_plan_normalize 不同:`join(rustDir,
    '<rel>.rs')`(rustDir = src-tauri/src/features)与
    `join(root, 'src-tauri/<rel>.rs')`
    (root = pinvou3-app)均为单文件读取。统一按「以 .rs 结尾的
    字符串字面量即一个 src-tauri 源读取」归一化——未来新增读取自动
    纳入路由锁,不会 fail-open。
    """
    targets = set()
    for literal in re.findall(r"['\"]([^'\"]*\.rs)['\"]", consent_test):
        if literal.startswith("src-tauri/"):
            # join(root, 'src-tauri/<rel>.rs'):root 即 pinvou3-app/。
            targets.add("pinvou3-app/" + literal)
        else:
            targets.add("pinvou3-app/src-tauri/src/features/" + literal)
    return sorted(targets)


def _strip_full_line_js_comments(source):
    """Drop lines whose first non-blank characters open a // comment.

    The limit-pin test files carry only full-line comments (no trailing //
    after code), so this is exact there; it keeps comment prose that merely
    mentions a read-shaped call from tripping the literal inventory below.
    """
    return "\n".join(
        line for line in source.splitlines() if not line.lstrip().startswith("//")
    )


def _extract_limit_pin_read_targets(source):
    """Derive every src-tauri read target of a limit-pin node test.

    Two call shapes are used by the limit pins:

    - `read('app', 'commands', 'chat.rs')` — a local helper that prefixes
      `src-tauri/src`;
    - `path.join(here, '..', 'src-tauri', 'src', 'features', ..., 'macos.rs')`
      — an explicit join from the test directory.

    Both normalize to a repo-relative `pinvou3-app/src-tauri/src/...` path.
    Only `.rs` targets are returned: `readSrc(...)` reads the frontend tree,
    which `pinvou3-app/src/**` already routes, and the local helper
    definitions resolve to non-`.rs` paths.

    Fail-closed three ways, mirroring _extract_contract_read_targets /
    _extract_readme_claims_read_targets:

    - every `read(...)` call must consist solely of quoted string literals:
      template-literal, bare-variable, or computed arguments RAISE instead
      of being silently skipped (a partial parse would mis-derive a bogus
      target and misdirect whoever fixes the failure);
    - a `path.join(...)` whose quoted parts include a `.rs` literal must be
      fully literal except for the `here` base argument — a spread or other
      identifier would expand to segments the extractor cannot see, so it
      raises rather than silently mis-deriving;
    - a literal inventory backstops shapes the call regex cannot see at all
      (a renamed helper, nested parens, any computed path): every
      filename-shaped quoted `.rs` literal in comment-stripped source must
      be the final segment of some derived target, so a future read cannot
      be added without either being routed or raising here. Literals with
      whitespace are prose (message strings), not filenames, and exempt.
    The caller additionally pins the derived count, so a refactor that
    shrinks the derived set turns red.
    """
    stripped = _strip_full_line_js_comments(source)
    targets = set()
    for kind, call in re.findall(r"\b(read|path\.join)\(([^()]*)\)", stripped):
        literals = re.findall(r"['\"]([^'\"]*)['\"]", call)
        if kind == "path.join" and not any(
            literal.endswith(".rs") for literal in literals
        ):
            # Helper definitions (`path.join(here, '..', 'src-tauri', 'src',
            # ...segments)`) resolve to non-`.rs` prefixes; excluded above.
            continue
        residual = re.sub(r"['\"][^'\"]*['\"]", "", call)
        if kind == "read":
            # Every `read(` match is a genuine target call (the helper is
            # defined as `const read = (...segments) =>`), so it must be all
            # literals: anything left after removing them — template ticks,
            # bare identifiers, computed expressions — raises.
            if re.search(r"[^,'\s]", residual):
                raise AssertionError(
                    "limit-pin read 目标参数含非字面量(模板串/裸变量/计算值),"
                    f"路由锁无法派生其读取目标: {call!r}"
                )
        else:
            tokens = [token for token in re.split(r"[,\s]+", residual) if token]
            unknown = [token for token in tokens if token != "here"]
            if unknown:
                raise AssertionError(
                    "limit-pin path.join 目标参数含未允许的非字面量"
                    f"(仅 here 基参可裸写): {call!r}"
                )
        if not literals:
            raise AssertionError(
                f"limit-pin {kind} 目标未解析出任何字符串字面量: {call!r}"
            )
        if "src-tauri" in literals:
            relative = "/".join(literals[literals.index("src-tauri"):])
        else:
            relative = "src-tauri/src/" + "/".join(literals)
        if relative.endswith(".rs"):
            targets.add("pinvou3-app/" + relative)
    inventory = {
        literal
        for literal in re.findall(r"['\"]([^'\"]*\.rs)['\"]", stripped)
        if " " not in literal
    }
    unmatched = sorted(
        literal
        for literal in inventory
        if not any(target.endswith("/" + literal) for target in targets)
    )
    if unmatched:
        raise AssertionError(
            "limit-pin 测试存在提取器无法派生的 .rs 读取(改回已知 read()/"
            f"path.join() 字面量形态或同步本提取器): {unmatched}"
        )
    return sorted(targets)


def _extract_readme_claims_read_targets(claims_test):
    """从 readme_connector_claims.test.js 源码派生全部仓库根 README 读取目标。

    claims 表的 `file: "README*.md"` 字符串字面量即一个仓库根读取目标
    (测试经 repoRoot 拼接读取)。未来新增 README 读取自动纳入路由锁,
    不会 fail-open。单引号/双引号、冒号后空白都接受;派生结果为空即红
    (claims 表形态变更须同步本提取器)——静默空结果会让路由锁整体失效。
    """
    targets = sorted(
        {m[1] for m in re.findall(r"file:\s*(['\"`])([^'\"`]+)\1", claims_test)}
    )
    # 非字面量值 fail-closed:计算值行(`file: readmeFor(lang)`)主正则看不见,
    # 派生结果却因其他字面量行仍非空——新增 README 读取静默逃出路由锁。逐行
    # 检查 file 值必须为完整的引号字面量(模板串/单双引号皆可):只查开头引号
    # 会放过 quote 打头的拼接/插值值(`file: "README" + s + ".md"` 以引号开头
    # 却是计算值),主正则把表达式切成错误目标;模板串含 ${…} 插值同样算计算值。
    for raw in re.findall(r"\bfile:\s*([^,}\n]+)", claims_test):
        value = raw.strip()
        if not re.fullmatch(r"'[^']*'|\"[^\"]*\"|`[^`]*`", value) or "${" in value:
            raise AssertionError(
                "claims 行 file 值不是完整的静态引号字面量,路由锁无法派生其读取目标"
                f"(改为字面量或同步本提取器): {value}"
            )
    if not targets:
        raise AssertionError(
            "readme claims 表未派生出任何 README 读取目标——读取形态变更须同步本提取器"
        )
    return targets


def _extract_install_contract_script_reads(contract_test):
    """从 connector_online_install_contract.test.js 源码派生 scripts/ 读取目标。

    `read("scripts", "x.sh")` 与任意段数的 `read("scripts", "a", "b", …)` 字面量
    (单双引号、跨行皆可)各成一个 pinvou3-app/scripts/ 读取目标;`read("scripts", …)`
    调用里解析不出字符串字面量即红——与 _extract_contract_read_targets 同款
    fail-closed:提取器看不见的读取,路由锁就拦不住删除路由的回归。
    """
    targets = []
    for args in re.findall(
        r"read\(\s*['\"]scripts['\"]\s*,?\s*([^)]*)\)", contract_test, re.S
    ):
        parts = re.findall(r"['\"]([^'\"]*)['\"]", args)
        if not parts:
            raise AssertionError(f"无法解析的 scripts 读取目标: {args}")
        targets.append("pinvou3-app/scripts/" + "/".join(parts))
    # 非字面量首参 fail-closed:变量/模板串/表达式首参的 read(…) 主正则看不见,
    # 派生结果却因其他字面量读取仍非空——新增读取静默逃出路由锁(经变异验证
    # fail-open)。枚举每个 read( 调用,首参必须是完整的引号字面量(整个表达式,
    # 不只是开头引号):quote 打头的拼接首参(如 "scr"+"ipts")骗得过开头引号
    # 检查,主正则却照旧看不见它,读取静默逃出路由锁(评审指出的残余 fail-open;
    # 与下方其余参数的 fullmatch 同口径)。宁可误红也不 fail-open;注释里提及
    # read( 形态时同样须保持字面量示例形态。
    for call_head in re.findall(
        r"(?<![A-Za-z0-9_$.])read\s*\(\s*([^,)]*)", contract_test, re.S
    ):
        first = call_head.strip()
        if not re.fullmatch(r"'[^']*'|\"[^\"]*\"", first):
            raise AssertionError(
                "read() 首参必须是完整的字符串字面量(开头引号检查放得过拼接/"
                "插值首参,读取会静默逃出路由锁,改为字面量或同步本提取器): "
                f"{first}"
            )
    # scripts 首参调用的其余参数必须各自是完整的引号字面量(整个表达式,不只是
    # 开头引号):拼接/插值/计算后参会被主正则切成错误目标,而派生结果因其他
    # 字面量读取仍非空——`read("scripts", "a" + name + ".sh")` 会静默派生出
    # 不存在的路径,真实读取逃出路由锁(fail-open)。逐参数 fullmatch 完整引号
    # 形态,解析不出即红(宁可误红也不 fail-open;注释里提及 read( 形态时同样
    # 须保持字面量示例形态)。空参数(尾逗号)跳过。
    for rest in re.findall(
        r"read\s*\(\s*['\"]scripts['\"]\s*,\s*([^)]*)\)", contract_test, re.S
    ):
        for arg in rest.split(","):
            arg = arg.strip()
            if arg and not re.fullmatch(r"'[^']*'|\"[^\"]*\"", arg):
                raise AssertionError(
                    "read(\"scripts\", …) 的每个参数都必须是完整的字符串字面量"
                    "(拼接/插值/变量参数会派生出错误目标而静默逃出路由锁,"
                    f"改为字面量或同步本提取器): read(\"scripts\", {rest})"
                )
    if not targets:
        raise AssertionError(
            "connector_online_install_contract.test.js 未派生出任何 scripts/ 读取目标"
            "——读取形态变更须同步本提取器"
        )
    return sorted(set(targets))


def _extract_install_contract_src_tauri_reads(contract_test):
    r"""从 connector_online_install_contract.test.js 源码派生全部 src-tauri 读取目标。

    `read("src-tauri", …)` 多段字面量逐段拼接成精确文件目标;无扩展名的
    字面量段落累积为目录前缀,带文件扩展名(.rs/.jsx/.js/.mjs/.sh/.json/.md)
    的字面量发射目标且**不消费**前缀——三元选择分支(connector === "lark-cli"
    ? "feishu.rs" : …)的三个分支字面量因此各成一条目标。三元比较分支的
    字面量(`\w+ === "…"` 形态)先剔除,不参与路径拼接。首参必须是完整的
    引号字面量 "src-tauri"(scripts 读取由 _extract_install_contract_script_reads
    锁定,前端 src 读取天然被前端任务触发,均不在本提取器范围);含计算段
    (osDir/archDir 变量)的调用按字面前缀目录派生 `/**` 目录目标——路由宁过
    勿漏。精确文件目标必须真实存在(注释里提及的 .rs 不在 read( 内,不受
    影响);目录目标其目录必须存在。派生结果为空即红。
    """
    targets = set()
    for args in re.findall(r"read\(([^)]*)\)", contract_test, re.S):
        parts = re.findall(r'"([^"]*)"', args)
        if not parts or parts[0] != "src-tauri":
            continue
        if not re.match(r'\s*"src-tauri"', args):
            raise AssertionError(
                f"read() 首参必须是完整的 \"src-tauri\" 字面量: {args[:80]}"
            )
        # 剔除比较分支字面量(三元条件),它们不是路径段。
        args_wo_cmp = re.sub(r'\w+\s*===\s*"[^"]*"', "", args)
        # 逐项切分:引号字面量内容 vs 标识符(变量参数,单组交替下捕获为 '')。
        items = re.findall(r'"([^"]*)"|[A-Za-z_$][A-Za-z0-9_$.]*', args_wo_cmp)
        computed_idx = next((i for i, s in enumerate(items) if s == ""), None)
        prefix = ["pinvou3-app/src-tauri"]
        emitted = 0
        for i, lit in enumerate(items[1:], start=1):
            if computed_idx is not None and i >= computed_idx:
                break  # 计算段之后的字面量不再参与精确拼接(路由取宽前缀)
            if re.search(r"\.(rs|jsx|js|mjs|sh|json|md)$", lit):
                targets.add("/".join(prefix + [lit]))
                emitted += 1
            else:
                prefix.append(lit)
        if computed_idx is not None:
            targets.add("/".join(prefix) + "/**")
        elif emitted == 0:
            raise AssertionError(
                f"read(\"src-tauri\", …) 未能派生任何文件目标(形态变更须同步"
                f"本提取器): {args[:80]}"
            )
    if not targets:
        raise AssertionError(
            "connector_online_install_contract.test.js 未派生出任何 src-tauri"
            " 读取目标——读取形态变更须同步本提取器"
        )
    for target in sorted(targets):
        if target.endswith("/**"):
            if not (ROOT / target[:-3]).is_dir():
                raise AssertionError(
                    f"派生的目录目标不存在(提取器解析出错误路径): {target}"
                )
        elif not (ROOT / target).is_file():
            raise AssertionError(
                f"派生的读取目标不存在(提取器解析出错误路径): {target}"
            )
    return sorted(targets)


def _extract_mcp_wheel_contract_src_tauri_reads(contract_test):
    """从 mcp_python_dependencies_contract.test.js 源码派生全部 src-tauri 读取目标。

    该测试的读取形态:`read('src-tauri/<rel>.rs')` 单引号整相对路径,每个以
    src-tauri/ 开头、.rs 结尾的引号字面量即一条精确文件目标(与
    _extract_consent_marker_read_targets 同款归一化)。manifest() 的模板串
    读取(resources/mcp-servers JSON)非 Rust 源,不在此列。目标必须真实
    存在;派生结果为空即红;数量断言防正则漂移——新增读取会使计数失配,
    强制同步提取器与路由。
    """
    targets = sorted(
        {
            "pinvou3-app/" + literal
            for literal in re.findall(r"'(src-tauri/[^']*\.rs)'", contract_test)
        }
    )
    if not targets:
        raise AssertionError(
            "mcp_python_dependencies_contract.test.js 未派生出任何 src-tauri"
            " 读取目标——读取形态变更须同步本提取器"
        )
    for target in targets:
        if not (ROOT / target).is_file():
            raise AssertionError(
                f"派生的读取目标不存在(提取器解析出错误路径): {target}"
            )
    return targets


def _frontend_filter_entries(workflow_text):
    """从 pr-check.yml 的 changes 块提取 frontend filter 的路径条目列表。"""
    changes = _changes_block(workflow_text)
    return _extract_quoted_paths(
        changes.split("            frontend:", maxsplit=1)[1].split(
            "            relay:", maxsplit=1
        )[0]
    )


def _matches_paths_filter(path, patterns):
    """Model paths-filter v4 some-with-excludes routing for policy examples."""
    included = any(
        fnmatchcase(path, pattern)
        for pattern in patterns
        if not pattern.startswith("!")
    )
    excluded = any(
        fnmatchcase(path, pattern[1:])
        for pattern in patterns
        if pattern.startswith("!")
    )
    return included and not excluded


def _changes_block(text):
    """changes job 的完整块(含注释);按路径路由的 pin 在其上继续切片。"""
    return _extract_job_block(text, "changes")


def _frontend_filter_paths(changes):
    """frontend filter 组的条目切片(frontend: 键到 relay: 键之间)。"""
    return changes.split("            frontend:", maxsplit=1)[1].split(
        "            relay:", maxsplit=1
    )[0]


def _dorny_filter_group_names(changes):
    """changes 映射内组层（12 空格缩进）的全部组名：从 filters: | 字面块
    起按映射边界结构化枚举——异缩进的「新组」落不进字面块、也就不构成
    组；文件别处的同缩进键不会被扫成幽灵组（round-9 评审：全文件 12 空
    格键正则扫捕同时有这两类盲区）。"""
    lines = changes.splitlines()
    start = None
    for number, line in enumerate(lines):
        if re.fullmatch(r" {10}filters: \|(?:\s*)", line):
            start = number + 1
            break
    if start is None:
        raise AssertionError("dorny filters literal block not found")
    names = []
    for line in lines[start:]:
        if line.strip() and not line.startswith(" " * 12):
            break  # dedent ends the literal block
        match = re.fullmatch(r" {12}(\S+):\s*", line)
        if match:
            names.append(match.group(1))
    if not names:
        raise AssertionError("no route groups found under the filters block")
    return names


def _dorny_filter_group(changes, group):
    """按 12 空格缩进锚定 dorny filter 组,只取该组的条目行。"""
    return re.search(
        rf"\n            {group}:\n((?:              .*(?:\n|$))+)", changes
    ).group(1)


JOB_HEADER = re.compile(r"^  (\S.*):\s*$")


def _extract_job_block(text, job):
    """提取单个 job 的完整 YAML 块:从它的 2 空格缩进键到下一个 job 键。

    本文件里 job 键只出现在 2 空格缩进,且每个 job 名只允许定义一次。
    """
    lines = text.splitlines()
    starts = [
        number
        for number, line in enumerate(lines)
        if JOB_HEADER.match(line) and JOB_HEADER.match(line).group(1) == job
    ]
    if len(starts) != 1:
        raise AssertionError(
            f"expected exactly one {job} job definition, found {len(starts)}"
        )
    start = starts[0]
    end = next(
        (
            number
            for number in range(start + 1, len(lines))
            if JOB_HEADER.match(lines[number])
        ),
        len(lines),
    )
    return "\n".join(lines[start:end]) + "\n"


def _extract_job_level_if(job_block):
    """提取 job 级 `if:` 的值并按行 strip 归一化:单行 `${{ }}` 或折叠 `>-` 块。

    只认 4 空格缩进的 `    if:`——job 级键;步骤级 `if:` 在 8 空格缩进,
    不会命中。折叠块取其后所有缩进 >= 5 空格的行,遇到空行或下一个 job 级
    键(缩进 <= 4)即止:截断会让调用方的全文比对红掉(fail closed),
    而不是把残缺的值当作完整 pin 静默通过。
    """
    lines = job_block.splitlines()
    starts = [number for number, line in enumerate(lines) if re.match(r"^    if:", line)]
    if len(starts) != 1:
        raise AssertionError(
            "expected exactly one job-level `if:` in the job block, "
            f"found {len(starts)}"
        )
    start = starts[0]
    value = lines[start][len("    if:"):].strip()
    if value != ">-":
        return value
    folded = []
    for line in lines[start + 1:]:
        stripped = line.strip()
        if not stripped:
            break
        if len(line) - len(line.lstrip(" ")) <= 4:
            break
        folded.append(stripped)
    return "\n".join(folded)


_STEP_NAME = re.compile(r"^      - name: (.*)$")


def _steps_of(job_block):
    """Split a job block into ordered (name, step-text) pairs on exact name lines.

    Each step anchors on its own `      - name: ` line rather than slicing at
    the first occurrence of a pinned name: a decoy step whose name merely
    *contains* a pinned name can neither capture a first-occurrence slice
    nor evade the line-exact uniqueness pin — the two pin styles must be
    used as a pair.
    """
    lines = job_block.splitlines()
    indices = [i for i, line in enumerate(lines) if _STEP_NAME.match(line)]
    steps = []
    for pos, i in enumerate(indices):
        end = indices[pos + 1] if pos + 1 < len(indices) else len(lines)
        steps.append((_STEP_NAME.match(lines[i]).group(1), "\n".join(lines[i:end])))
    return steps


def _step_named(job_block, name):
    """Return the one step whose name equals `name`.

    A missing or duplicate name raises (fail closed).
    """
    matches = [text for step_name, text in _steps_of(job_block) if step_name == name]
    if len(matches) != 1:
        raise AssertionError(
            f"expected exactly one step named {name!r}, found {len(matches)}"
        )
    return matches[0]


def _step_if_tokens(step_body):
    """Normalize a step-level `if:` value into a token stream.

    Accepts folded (`if: >-`) and inline (`if: ${{ ... }}`) spellings:
    pinning the folded scalar's layout shape would false-fail a
    semantically identical YAML reflow — exactness lives in the token
    stream, not the line shape. Whitespace/paren normalization also
    applies inside string literals; fine for the pinned literals
    ('push', 'true'), revisit before reusing this on literals containing
    spaces or parens.
    """
    lines = step_body.splitlines()
    idx = next(i for i, line in enumerate(lines) if line.strip().startswith("if:"))
    first = lines[idx].strip()
    head = first[len("if:"):]
    if head.strip() not in (">-", "|-", ">", "|"):
        return " ".join(head.split())
    indent = len(lines[idx]) - len(lines[idx].lstrip(" "))
    chunk = []
    for line in lines[idx + 1:]:
        if not line.strip() or (len(line) - len(line.lstrip(" "))) <= indent:
            break
        chunk.append(line)
    return " ".join(" ".join(chunk).split())


# Round-52 review: 每个 required-gate 消费其结果的 job 的 job 级 `if:` 全文。
# 折叠块(cli-test/cli-lint 等)的 `${{ }}` 末行(或单行形式的行尾)被追加
# `&& false` 时,该腿静默 skip 而 required-gate 的 success|skipped 循环照单
# 全收——下方 assertIn 级别的路由片段 pin 全绿。这里逐 job 断言提取出的
# `if:` 值与钉死文本完全相等:任何追加、删支、改写都红。(commit-message/
# version-consistency/changes 不在表内:它们的 skip 走的是 required-gate 的
# `!= success` 基础检查,skip 即红,不属于本 bypass 类。)
_CLI_LEG_JOB_IF = (
    "${{\n"
    "!cancelled() &&\n"
    "github.event.action != 'closed' &&\n"
    "(\n"
    "github.event_name == 'push' ||\n"
    "(\n"
    "github.event_name == 'merge_group' &&\n"
    "(\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "needs.changes.outputs.rust_full == 'true'\n"
    ")\n"
    ") ||\n"
    "(\n"
    "github.event_name == 'pull_request' &&\n"
    "github.event.pull_request.draft == false &&\n"
    "(\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "needs.changes.outputs.rust_full == 'true'\n"
    ")\n"
    ")\n"
    ")\n"
    "}}"
)
# cli-lint 与 cli-test 同形,外加 cli_dependencies 腿:dependency-policy-only
# PR(deny.toml/guard 脚本/pr-check.yml)必须在合并前到达 cargo-deny 步,
# 与 rust-lint 的"deny.toml 策略改动不静默漏检"契约同构(2026-12-11 评审:
# 此前 job 触发落后于步级门)。
_CLI_LINT_JOB_IF = (
    "${{\n"
    "!cancelled() &&\n"
    "github.event.action != 'closed' &&\n"
    "(\n"
    "github.event_name == 'push' ||\n"
    "(\n"
    "github.event_name == 'merge_group' &&\n"
    "(\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "needs.changes.outputs.rust_full == 'true' ||\n"
    "needs.changes.outputs.cli_dependencies == 'true'\n"
    ")\n"
    ") ||\n"
    "(\n"
    "github.event_name == 'pull_request' &&\n"
    "github.event.pull_request.draft == false &&\n"
    "(\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "needs.changes.outputs.rust_full == 'true' ||\n"
    "needs.changes.outputs.cli_dependencies == 'true'\n"
    ")\n"
    ")\n"
    ")\n"
    "}}"
)
# rust-loongarch64-check 的路由与 cli-test/macos-cli-check 同形(push 无条件、
# merge_group/ready PR 按 rust_full/cli_rust/knowledge_rust),差异只在输出
# 集合:该 leg 交叉检查三个 workspace,所以知识库变更也触发它。
_LOONGARCH64_JOB_IF = (
    "${{\n"
    "!cancelled() &&\n"
    "github.event.action != 'closed' &&\n"
    "(\n"
    "github.event_name == 'push' ||\n"
    "(\n"
    "github.event_name == 'merge_group' &&\n"
    "(\n"
    "needs.changes.outputs.rust_full == 'true' ||\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "needs.changes.outputs.knowledge_rust == 'true'\n"
    ")\n"
    ") ||\n"
    "(\n"
    "github.event_name == 'pull_request' &&\n"
    "github.event.pull_request.draft == false &&\n"
    "(\n"
    "needs.changes.outputs.rust_full == 'true' ||\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "needs.changes.outputs.knowledge_rust == 'true'\n"
    ")\n"
    ")\n"
    ")\n"
    "}}"
)
_RUST_FULL_JOB_IF = (
    "${{\n"
    "!cancelled() &&\n"
    "(\n"
    "github.event_name == 'push' ||\n"
    "(\n"
    "github.event_name == 'pull_request' &&\n"
    "github.event.pull_request.draft == false &&\n"
    "(\n"
    "needs.changes.outputs.rust_full == 'true' ||\n"
    "needs.changes.outputs.cli_rust == 'true' ||\n"
    "(\n"
    "needs.changes.outputs.rust_code == 'true' &&\n"
    "contains(github.event.pull_request.labels.*.name, 'ci:full-rust')\n"
    ")\n"
    ")\n"
    ")\n"
    ")\n"
    "}}"
)
GATE_JOB_LEVEL_IFS = {
    "fast-gate": (
        "${{ (github.event_name == 'pull_request' && "
        "github.event.action != 'closed') || "
        "github.event_name == 'merge_group' }}"
    ),
    "frontend-test": (
        "${{ !cancelled() && github.event.action != 'closed' && "
        "(github.event_name == 'pull_request' || "
        "github.event_name == 'merge_group') && "
        "(needs.changes.outputs.frontend == 'true' || "
        "needs.changes.outputs.pet == 'true') }}"
    ),
    # relay-test runs on drafts as well: the suite is short and draft
    # feedback beats a queue-time surprise on relay-touching changes.
    "relay-test": (
        "${{ !cancelled() && needs.changes.outputs.relay == 'true' && "
        "(github.event_name == 'merge_group' || github.event_name == 'pull_request') }}"
    ),
    "release-contract-test": (
        "${{ !cancelled() && github.event.action != 'closed' && "
        "needs.changes.outputs.release_contract == 'true' && "
        "(github.event_name != 'pull_request' || "
        "github.event.pull_request.draft == false) }}"
    ),
    # knowledge-rust/cli-test share the push-unconditional shape since
    # 2026-10: main push refreshes the cache namespace even on
    # non-knowledge merges (PRs never save; a paths-gated writer ages out).
    # Drafts skip like every other heavy leg.
    "knowledge-rust": (
        "${{\n"
        "!cancelled() &&\n"
        "github.event.action != 'closed' &&\n"
        "(\n"
        "github.event_name == 'push' ||\n"
        "(\n"
        "github.event_name == 'merge_group' &&\n"
        "(\n"
        "needs.changes.outputs.knowledge_rust == 'true' ||\n"
        "needs.changes.outputs.knowledge_dependencies == 'true'\n"
        ")\n"
        ") ||\n"
        "(\n"
        "github.event_name == 'pull_request' &&\n"
        "github.event.pull_request.draft == false &&\n"
        "(\n"
        "needs.changes.outputs.knowledge_rust == 'true' ||\n"
        "needs.changes.outputs.knowledge_dependencies == 'true'\n"
        ")\n"
        ")\n"
        ")\n"
        "}}"
    ),
    # rust-lint got the same main-push refresh, but keeps its draft
    # fmt-only fast pass: no draft clause here (RUN_HEAVY_RUST_CHECKS
    # degrades drafts instead).
    "rust-lint": (
        "${{\n"
        "!cancelled() &&\n"
        "github.event.action != 'closed' &&\n"
        "(\n"
        "github.event_name == 'push' ||\n"
        "needs.changes.outputs.rust_code == 'true' ||\n"
        "needs.changes.outputs.rust_dependencies == 'true'\n"
        ")\n"
        "}}"
    ),
    "rust-test": (
        "${{\n"
        "!cancelled() &&\n"
        "github.event.action != 'closed' &&\n"
        "(\n"
        "github.event_name == 'push' ||\n"
        "(\n"
        "github.event_name == 'merge_group' &&\n"
        "needs.changes.outputs.rust_full == 'true'\n"
        ") ||\n"
        "(\n"
        "github.event_name == 'pull_request' &&\n"
        "github.event.pull_request.draft == false &&\n"
        "(\n"
        "needs.changes.outputs.rust_full == 'true' ||\n"
        "(\n"
        "needs.changes.outputs.rust_code == 'true' &&\n"
        "contains(github.event.pull_request.labels.*.name, 'ci:full-rust')\n"
        ")\n"
        ")\n"
        ")\n"
        ")\n"
        "}}"
    ),
    "cli-test": _CLI_LEG_JOB_IF,
    "cli-lint": _CLI_LINT_JOB_IF,
    "windows-rust-test": _RUST_FULL_JOB_IF,
    "macos-rust-check": _RUST_FULL_JOB_IF,
    "macos-codex-runtime-test": (
        "${{ !cancelled() && github.event.action != 'closed' && "
        "needs.changes.outputs.acp_runtime == 'true' && "
        "(github.event_name != 'pull_request' || "
        "github.event.pull_request.draft == false) }}"
    ),
    "macos-cli-check": _CLI_LEG_JOB_IF,
    "rust-loongarch64-check": _LOONGARCH64_JOB_IF,
    "windows-codex-runtime-test": (
        "${{ !cancelled() && github.event.action != 'closed' && "
        "(needs.changes.outputs.windows_codex == 'true' || "
        "needs.changes.outputs.acp_runtime == 'true') && "
        "(github.event_name != 'pull_request' || "
        "github.event.pull_request.draft == false) }}"
    ),
    "windows-rustup-repair-test": (
        "${{ !cancelled() && github.event.action != 'closed' && "
        "needs.changes.outputs.windows_rustup_repair == 'true' && "
        "(github.event_name != 'pull_request' || "
        "github.event.pull_request.draft == false) }}"
    ),
}

# Round-52 review: the suite pins these steps via name+`if` assertIn or the
# first split match, so a same-named decoy copy can satisfy the pin while the
# real step's routing is switched off (mutation-verified bypass class). Each
# pinned step name must appear exactly once inside its job block.
# Round-29 review correction of the stale round-28 note: windows-rust-test IS
# in the table now (see the Round-28 review MINOR-6b entry below); its step-name
# uniqueness is ALSO covered job-wide by the round-45 duplicate-step assertion
# in test_windows_rust_test_parallel_phases_preserve_routing_and_coverage —
# the entry's own tooth is deletion detection (exactly-once: 0 ≠ 1), on top
# of that job-wide duplicate check.
PINNED_GATE_STEP_NAMES = {
    "fast-gate": (
        "Checkout (含 submodule,fork 为 public 直接拉)",
        "workflow lint (actionlint)",
    ),
    "cli-test": (
        "Install Tauri Linux system dependencies",
        "Set up zram and swap",
        "cargo test (all targets, no-fail-fast)",
        "cargo compile check (push)",
        "cargo test (adapter-gaia test-support)",
        "cargo compile check (push, adapter-gaia test-support)",
    ),
    "cli-lint": (
        "Install Tauri Linux system dependencies",
    ),
    "rust-test": (
        "cargo test --lib --no-run（编译链接测试二进制）",
        "cargo test --lib（含 strict_mode 回归；真 bge-m3/vLLM 测试已 #[ignore]）",
        "cargo test --lib --no-run (push main 仅编译暖 cache)",
    ),
    "knowledge-rust": (
        "cargo clippy (hard gate, lib/bins/tests + server)",
    ),
    "rust-loongarch64-check": (
        "Set up the pinned loong64 cross toolchain (sha256-pinned asset)",
        "Set up the deepin glibc-2.38 loong64 sysroot",
        "cargo check src-tauri (loongarch64 cross)",
        "cargo check pinvou-knowledge (loongarch64 cross, incl. tests)",
        "cargo check pinvou-cli (loongarch64 cross)",
    ),
    "macos-rust-check": (
        "macOS Rust all-targets check",
        "macOS computer_use unit tests",
        "macOS full lib tests (native regression, push only)",
        "Install both targets (universal bundle smoke, push only)",
        "Node.js (universal bundle smoke, push only)",
        "Install frontend deps (universal bundle smoke, push only)",
        "Cargo build (release-fast smoke, push only)",
        "Tauri bundle smoke (verify dmg/app packaging, bundle-chain changes only)",
        "Prune release artifacts before the cache save (push only)",
        "Verify script (plist/usage-key/bundle targets checks, push only)",
        "Probe and export the macOS lld link flags",
    ),
    # Round-28 review MINOR-6b (translated, round-29): the two gated-test steps were not in
    # this table before — the uniqueness guard (exactly-once anti-decoy) did not cover
    # them, so an echo-laundered empty-shell step could bypass every same-named assertIn
    # pin. Both jobs joined the table. (The windows-rust-test entry additionally
    # duplicates the round-45 job-wide duplicate-step assertion's uniqueness direction;
    # its own tooth is deletion detection.)
    "windows-rust-test": (
        "pinvou-cli Windows-gated unit tests",
    ),
    "macos-cli-check": (
        "pinvou-cli macOS-gated unit tests",
    ),
}


class CiGatePolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pr_workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        cls.release_workflow = RELEASE_WORKFLOW.read_text(encoding="utf-8")

    def test_full_release_only_runs_for_version_or_manual_trigger(self):
        trigger = self.release_workflow.split("\non:", maxsplit=1)[1].split(
            "\npermissions:", maxsplit=1
        )[0]
        self.assertNotIn("pull_request:", trigger)
        self.assertIn("push:", trigger)
        self.assertIn("paths:\n      - 'VERSION'", trigger)
        self.assertIn("workflow_dispatch:", trigger)
        self.assertIn("cancel-in-progress: false", self.release_workflow)

    def test_release_workflow_does_not_reference_retired_web_template(self):
        for retired_reference in (
            "test:web-template-packaging",
            "prepare:web-template",
            "resources/common/web-template",
            "网页模板发布前冒烟",
        ):
            self.assertNotIn(
                retired_reference,
                self.release_workflow,
                f"发布流程仍引用已退役网页模板: {retired_reference}",
            )

    def test_pull_request_has_lightweight_release_contract_gate(self):
        self.assertIn("release_contract:", self.pr_workflow)
        self.assertIn("  release-contract-test:", self.pr_workflow)
        self.assertIn(
            "needs.changes.outputs.release_contract == 'true'",
            self.pr_workflow,
        )
        required_gate = self._required_gate()
        self.assertIn("- release-contract-test", required_gate)
        self.assertIn(
            '"release-contract-test:$RELEASE_CONTRACT_RESULT"',
            required_gate,
        )

    def test_pr_submodule_verifier_strictly_matches_the_published_tag(self):
        verifier = PUBLIC_SUBMODULE_VERIFIER.read_text(encoding="utf-8")
        verifier_gate = self.pr_workflow.split(
            "- name: 公开底座 gitlink 可达性", maxsplit=1
        )[1].split("- name: 初始化公共底座 submodule", maxsplit=1)[0]
        self.assertIn("./scripts/verify-public-submodule.sh", verifier_gate)
        self.assertNotIn("--allow-registered-candidate", verifier_gate)
        self.assertNotIn("LOCAL_SECURITY_HEAD", verifier)
        self.assertIn('[[ "$tag_target" != "$gitlink" ]]', verifier)
        self.assertIn('PINVOU_CODEWHALE_BRANCH="pinvou3-clean"', verifier)
        self.assertIn('PINVOU_CODEWHALE_TAG="pinvou-v0.9.12-r3"', verifier)
        self.assertIn('[[ "$branch_target" != "$gitlink" ]]', verifier)
        self.assertIn('[[ "$branch_target" != "$tag_target" ]]', verifier)
        self.assertIn("unknown argument", verifier)

    def test_pr_modes_and_stacked_pr_triggers_are_explicit(self):
        trigger = self.pr_workflow.split("\non:", maxsplit=1)[1].split(
            "\npermissions:", maxsplit=1
        )[0]
        pull_request_trigger = trigger.split("\n  pull_request:", maxsplit=1)[
            1
        ].split("\n  merge_group:", maxsplit=1)[0]
        active_pull_request_trigger = "\n".join(
            line
            for line in pull_request_trigger.splitlines()
            if not line.lstrip().startswith("#")
        )
        self.assertNotIn("branches:", active_pull_request_trigger)
        self.assertIn("ready_for_review", pull_request_trigger)
        self.assertIn("converted_to_draft", pull_request_trigger)

        frontend = self.pr_workflow.split(
            "\n  frontend-test:", maxsplit=1
        )[1].split("\n  relay-test:", maxsplit=1)[0]
        self.assertIn("github.event.pull_request.draft == false", frontend)
        self.assertIn("Ready PR 定向浏览器 smoke", frontend)
        self.assertIn("Merge Queue diff-selected browser smoke", frontend)
        self.assertIn("github.event.merge_group.base_sha", frontend)
        self.assertIn("github.event.merge_group.head_sha", frontend)
        self.assertEqual(frontend.count("select-frontend-smokes.mjs"), 2)
        self.assertNotIn("npm run test:browser-smoke", frontend)
        self.assertEqual(frontend.count("npm run test:markdown"), 0)

    def test_static_analysis_gate_configs_route_to_frontend_test(self):
        # The static-analysis gates (oxlint/Biome/knip/jsconfig/audit-compat)
        # only run inside frontend-test, so their config files must be in the
        # frontend path filter; otherwise a config-only PR skips every gate
        # that consumes the file it changed.
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        frontend_paths = _frontend_filter_paths(changes)
        for path in (
            "pinvou3-app/.oxlintrc.json",
            "pinvou3-app/biome.jsonc",
            "pinvou3-app/knip.json",
            "pinvou3-app/jsconfig.json",
            "pinvou3-app/eslint.config.mjs",
            "pinvou3-app/scripts/audit-compat.mjs",
        ):
            self.assertIn(
                path,
                frontend_paths,
                f"静态门禁配置 {path} 不在 frontend filter 中,config-only PR 会静默跳过 frontend-test",
            )

    def test_webui_wrapper_routes_to_frontend_test_with_suite_wired(self):
        # run-webui-smoke.mjs is consumed only inside frontend-test (the
        # diff-selected test:webui entry), and its behavior suite
        # scripts/tests/run-webui-smoke.test.mjs is executed by
        # version-consistency from an explicit file list. Miss either
        # registration and a wrapper-only PR loses every gate over the file
        # it changed (round-2 review of PR #745 found both holes: the
        # selector branch existed but the filter never routed the path, and
        # the suite only ever ran locally).
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        # Extracted entries, not raw substrings: a trailing-comment decoy
        # ("- 'other' # was 'run-webui-smoke.mjs'") must not satisfy this
        # pin (round-42 extractor discipline; unrecognized entry shapes
        # fail closed). Round-3 review of PR #745.
        frontend_paths = _extract_quoted_paths(_frontend_filter_paths(changes))
        self.assertIn(
            "pinvou3-app/scripts/run-webui-smoke.mjs",
            frontend_paths,
            "webui wrapper 不在 frontend filter 中,wrapper-only PR 会静默跳过 frontend-test",
        )
        # Inline-stripped (round-4 review R3 of PR #745): whole-line
        # stripping alone lets a suite that was removed from the live list
        # survive as a trailing comment on another list line, keeping this
        # membership pin green while version-consistency never runs it.
        version_consistency = _without_inline_comments(
            self.pr_workflow.split(
                "\n  version-consistency:", maxsplit=1
            )[1].split("\n  changes:", maxsplit=1)[0]
        )
        self.assertIn(
            "scripts/tests/run-webui-smoke.test.mjs",
            version_consistency,
            "wrapper 套件未接入 version-consistency 的显式 node --test 列表,CI 永不执行",
        )

    def test_node_suites_under_scripts_tests_are_all_wired(self):
        # Nothing auto-discovers scripts/tests/*.test.mjs:
        # version-consistency's explicit node --test list is the only
        # runner (the PR #745 round-2 review found a suite that only ever
        # ran locally). Pin both directions so the class stays closed:
        # every suite on disk must be listed (a forgotten new suite
        # silently never runs), and every listed scripts/tests entry must
        # exist (a renamed suite must not leave a dead entry green).
        # Inline-stripped (round-4 review R3 of PR #745): a trailing
        # comment on a live list line must not count a removed suite as
        # "listed" — whole-line stripping alone left that hole open.
        version_consistency = _without_inline_comments(
            self.pr_workflow.split("\n  version-consistency:", maxsplit=1)[1].split(
                "\n  changes:", maxsplit=1
            )[0]
        )
        listed = set(
            re.findall(
                r"scripts/tests/[A-Za-z0-9_./-]+\.test\.mjs", version_consistency
            )
        )
        on_disk = {
            f"scripts/tests/{path.name}"
            for path in (ROOT / "scripts" / "tests").glob("*.test.mjs")
        }
        self.assertEqual(
            listed,
            on_disk,
            "scripts/tests node 套件与 version-consistency 显式列表不一致"
            "(缺失=永不执行;多余=死条目)",
        )

    def test_cross_language_contract_rust_sources_route_to_frontend_test(self):
        # multiagent_plan_normalize.test.mjs reads the Rust sources below for
        # cross-language contract pins (swarm contract text, same-snapshot
        # invariant, edit-resend replay, roster caps). If they are absent from
        # the frontend path filter, a Rust-only PR silently skips that node
        # gate — the same structural blind spot the static-analysis configs
        # above guard against.
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        frontend_paths = _frontend_filter_paths(changes)
        for path in (
            "pinvou3-app/src-tauri/src/features/assistant/**",
            "pinvou3-app/src-tauri/src/features/multiagent/transcripts.rs",
            "pinvou3-app/src-tauri/src/features/remote_control/manager/**",
            "pinvou3-app/src-tauri/src/features/sessions/**",
            "pinvou3-app/src-tauri/src/features/personas/mod.rs",
            "pinvou3-app/src-tauri/src/features/files/file_ingest.rs",
            "pinvou3-app/src-tauri/src/app/commands/multiagent.rs",
            "pinvou3-app/src-tauri/src/app/commands/chat.rs",
            "pinvou3-app/src-tauri/src/app/commands/memory.rs",
            "pinvou3-app/src-tauri/src/app/commands/interaction.rs",
            "pinvou3-app/src-tauri/src/app/commands/remote_control.rs",
            "pinvou3-app/src-tauri/src/app/commands/personas.rs",
            "pinvou3-app/src-tauri/src/lib.rs",
        ):
            self.assertIn(
                path,
                frontend_paths,
                f"跨语言契约测试读取的 Rust 源 {path} 不在 frontend filter 中,Rust-only PR 会静默跳过该 node 门禁",
            )

    def test_cross_language_contract_reads_fully_routed(self):
        # 上面的静态清单会随 .mjs 演进漂移:这里从
        # multiagent_plan_normalize.test.mjs 本身派生它读取的全部 src-tauri
        # 目标(单文件 read(...) 与 readdirSync 整目录拼接,单/双引号形式
        # 均归一化匹配),逐一断言 frontend filter 覆盖。给契约测试新增
        # Rust read 而不路由、或把已路由文件挪走,都会在这里失败(本套件
        # 在 fast-gate 每个 PR 必跑)。
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        frontend_paths = _extract_quoted_paths(_frontend_filter_paths(changes))
        contract_test = (
            ROOT / "pinvou3-app/tests/multiagent_plan_normalize.test.mjs"
        ).read_text(encoding="utf-8")

        targets = _extract_contract_read_targets(contract_test)

        self.assertTrue(
            targets,
            "未能从 multiagent_plan_normalize.test.mjs 解析出 src-tauri 读取目标",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"跨语言契约测试读取的 {target} 未被 frontend filter 覆盖,"
                "Rust-only 改动会静默跳过该 node 门禁",
            )

    def test_consent_marker_contract_reads_fully_routed(self):
        # consent_marker_frontend.test.mjs 读取三个 Rust 源做 marker 跨语言
        # 契约断言——Rust-only 改动把 marker 连同其 Rust 值 pin 一起 reword
        # 时,rust-test 与该 node 门禁自身都全绿,而 ToolStoreView 的
        # includes() 静默失配,告警降级为通用文案。从测试源码派生全部
        # .rs 读取目标逐一断言 frontend filter 覆盖;新增读取而未路由、
        # 或已路由文件被挪走,都会在这里失败(本套件在 fast-gate 每个 PR
        # 必跑)。
        frontend_paths = _frontend_filter_entries(self.pr_workflow)
        consent_test = (
            ROOT / "pinvou3-app/tests/consent_marker_frontend.test.mjs"
        ).read_text(encoding="utf-8")

        targets = _extract_consent_marker_read_targets(consent_test)

        # The quoted-literal regex is the parser's contract —
        # a refactor to template literals would silently shrink the target set
        # and unroute a source. A bare count fails just as loudly on that
        # shrinkage or regex rot, while legitimate growth stays fail-closed in
        # the coverage loop below until the new target is routed.
        self.assertEqual(
            len(targets),
            3,
            f"consent marker 契约测试读取目标漂移，实际解析出： {sorted(targets)}",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"consent marker 契约测试读取的 {target} 未被 frontend filter 覆盖,"
                "Rust-only 改动会静默跳过该 node 门禁",
            )

    def test_added_time_bounds_reads_fully_routed(self):
        # added_time_bounds_source.test.mjs pins shipped timeout literals
        # (steer 20s, rebind drain 60s, dbus-send 5s, GTK running-ack,
        # browser waitFor clamp, settings image-probe 60s, private-file read
        # cap, lib.rs log rotation) by reading the Rust sources directly.
        # For the waitFor clamp, the GTK running-ack, the settings probe, the
        # private-file read cap, and the lib.rs rotation those node pins are
        # the only Linux-executed teeth; rebind drain 60s
        # (rebind_baseline_drain_deadline_stays_at_60s) and dbus-send 5s
        # (dbus_send_timeout_stays_at_5s) additionally carry Rust-side value
        # pins (steer 20s in already-routed chat.rs is likewise Rust-pinned).
        # A Rust-only change to any source it reads must not silently skip
        # this node gate: derive the targets from the test source and assert
        # the frontend filter covers each one.
        self._assert_limit_pin_reads_fully_routed(
            "added_time_bounds_source.test.mjs", 8
        )

    def test_macos_ui_tree_deadline_reads_fully_routed(self):
        # macos_ui_tree_deadline.test.mjs pins the ui_tree 20s deadline by
        # reading macos.rs directly; the Rust-side assert builds its deadline
        # FROM the const inside a macOS-gated module, so it never executes on
        # Linux CI and this node pin is the only Linux-executed tooth on the
        # value. Same derive-and-assert contract as the sibling above.
        self._assert_limit_pin_reads_fully_routed(
            "macos_ui_tree_deadline.test.mjs", 1
        )

    def _assert_limit_pin_reads_fully_routed(self, name, expected):
        # The count pin keeps a refactor that shrinks the derived set
        # fail-closed; the extractor itself raises on call shapes it cannot
        # parse and on filename-shaped .rs literals no derived target
        # explains, so a future read cannot be added without either being
        # routed or failing loudly (本套件在 fast-gate 每个 PR 必跑).
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        frontend_paths = _extract_quoted_paths(_frontend_filter_paths(changes))
        source = (ROOT / "pinvou3-app/tests" / name).read_text(encoding="utf-8")
        targets = _extract_limit_pin_read_targets(source)
        self.assertEqual(
            len(targets),
            expected,
            f"{name}: derived src-tauri read targets drifted, parsed: {targets}",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"{name} reads {target}, which the frontend filter does not "
                "cover — a Rust-only change to it silently skips this node gate",
            )

    def test_readme_claims_reads_fully_routed(self):
        # readme_connector_claims.test.js 读取仓库根 README*.md 做连接器宣示
        # 锚定——README-only PR 若不在 frontend filter 中,frontend-test 被
        # 静默跳过,高亮清单漂移(删名/宣示占位卡)在该 node 门禁不可见。
        # 从测试源码派生全部 README 读取目标逐一断言 frontend filter 覆盖;
        # 新增读取而未路由、或已路由 README 被挪走,都会在这里失败(本套件
        # 在 fast-gate 每个 PR 必跑)。
        frontend_paths = _frontend_filter_entries(self.pr_workflow)
        claims_test = (
            ROOT / "pinvou3-app/tests/readme_connector_claims.test.js"
        ).read_text(encoding="utf-8")

        targets = _extract_readme_claims_read_targets(claims_test)

        self.assertTrue(
            targets,
            "未能从 readme_connector_claims.test.js 解析出 README 读取目标"
            "(claims 表 file: \"…\" 形态变更须同步 _extract_readme_claims_read_targets)",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"readme claims 测试读取的 {target} 未被 frontend filter 覆盖,"
                "README-only 改动会静默跳过该 node 门禁",
            )

    def test_install_contract_script_reads_routed(self):
        # connector_online_install_contract.test.js 读取 pinvou3-app/scripts/
        # 下的 smoke 脚本与 tauri/build.js 做 floor/HTTPS 钉扎——scripts-only
        # PR 若不在 frontend filter 中,frontend-test 被静默跳过,smoke floor
        # 漂移在该 node 门禁不可见(与本 PR 新增 dingtalk-smoke.sh 同批引入,
        # 路由缺口系 round-6 review 实证)。从测试源码派生全部 scripts/ 读取
        # 目标逐一断言 frontend filter 覆盖;新增读取而未路由会在这里失败
        #(本套件在 fast-gate 每个 PR 必跑)。
        frontend_paths = _frontend_filter_entries(self.pr_workflow)
        contract_test = (
            ROOT
            / "pinvou3-app/tests/connector_online_install_contract.test.js"
        ).read_text(encoding="utf-8")

        targets = _extract_install_contract_script_reads(contract_test)

        self.assertTrue(
            targets,
            "未能从 connector_online_install_contract.test.js 解析出 scripts/"
            " 读取目标(read(\"scripts\", …) 形态变更须同步"
            " _extract_install_contract_script_reads)",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"install contract 测试读取的 {target}"
                " 未被 frontend filter 覆盖,scripts-only 改动会静默跳过该"
                " node 门禁",
            )

    def test_install_contract_src_tauri_reads_fully_routed(self):
        # connector_online_install_contract.test.js 除 scripts/ 外还读取十处
        # src-tauri Rust 源与 platforms resources 锁(版本钉/HTTPS 门/重定向
        # 守卫断言都在这些源上)——Rust-only PR 若不在 frontend filter 中,
        # frontend-test 被静默跳过,契约漂移在该 node 门禁不可见。从测试
        # 源码派生全部 src-tauri 读取目标逐一断言 frontend filter 覆盖;
        # 新增读取而未路由、或已路由文件被挪走,都会在这里失败(本套件在
        # fast-gate 每个 PR 必跑)。
        frontend_paths = _frontend_filter_entries(self.pr_workflow)
        contract_test = (
            ROOT
            / "pinvou3-app/tests/connector_online_install_contract.test.js"
        ).read_text(encoding="utf-8")

        targets = _extract_install_contract_src_tauri_reads(contract_test)

        # 数量锁防正则漂移:一次重构若把字面量读改成模板串/计算值,派生
        # 集合会静默缩水而覆盖循环照常通过——计数失配宁可误红。
        self.assertEqual(
            len(targets),
            12,
            f"install contract src-tauri 读取目标漂移，实际解析出： {targets}",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"install contract 测试读取的 {target} 未被 frontend filter "
                "覆盖,Rust-only 改动会静默跳过该 node 门禁",
            )

    def test_mcp_wheel_contract_src_tauri_reads_fully_routed(self):
        # mcp_python_dependencies_contract.test.js 读取六处 src-tauri Rust 源
        # (wheel 钉扎/runtime bundle 提取断言)——Rust-only PR 若不在
        # frontend filter 中,frontend-test 被静默跳过,契约漂移在该 node
        # 门禁不可见。从测试源码派生全部 src-tauri 读取目标逐一断言
        # frontend filter 覆盖;新增读取而未路由会使计数锁失配,在这里失败
        #(本套件在 fast-gate 每个 PR 必跑)。
        frontend_paths = _frontend_filter_entries(self.pr_workflow)
        contract_test = (
            ROOT / "pinvou3-app/tests/mcp_python_dependencies_contract.test.js"
        ).read_text(encoding="utf-8")

        targets = _extract_mcp_wheel_contract_src_tauri_reads(contract_test)

        self.assertEqual(
            len(targets),
            6,
            f"mcp wheel contract src-tauri 读取目标漂移，实际解析出： {targets}",
        )
        for target in targets:
            self.assertTrue(
                _is_covered_by_trigger(target, frontend_paths),
                f"mcp wheel contract 测试读取的 {target} 未被 frontend filter "
                "覆盖,Rust-only 改动会静默跳过该 node 门禁",
            )

    def test_script_read_derivation_covers_quote_and_shape_variants(self):
        # 回归锁(round-7 review m4):scripts 派生正则此前只认双引号、单行、
        # 恰好 1~2 段的 `read("scripts", …)`;单引号 / 跨行 / 三段写法派生出
        # 零目标,路由锁随之静默失效(经变异验证 fail-open)。喂最小 fixture:
        # 三种变体都必须派生出来;字面量解析不出(变量参数)必须抛错而不是
        # 静默跳过;README 派生同样接受单引号。
        fixture = (
            "const a = read('scripts', 'future-smoke.sh');\n"
            "const b = read(\n  \"scripts\",\n  \"tauri\",\n  \"build.js\",\n);\n"
            "const c = read(\"scripts\", \"deep\", \"nested\", \"tool.mjs\");\n"
        )
        targets = _extract_install_contract_script_reads(fixture)
        self.assertEqual(
            targets,
            [
                "pinvou3-app/scripts/deep/nested/tool.mjs",
                "pinvou3-app/scripts/future-smoke.sh",
                "pinvou3-app/scripts/tauri/build.js",
            ],
        )
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads("read(\"scripts\", scriptName)")
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads("const x = 1;")
        # 回归锁(round-13 评审 P3):参数表达式只查开头引号会放过 quote 打头的
        # 拼接/插值——主正则把表达式切成错误目标而派生照常非空(fail-open)。
        # 逐参数完整字面量检查下必须抛错;全字面量的多段读取照常派生(上方
        # fixture 已断言)。
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads(
                "const a = read(\"scripts\", \"future-\" + name + \".sh\");\n"
                "const b = read(\"scripts\", \"tauri\", \"build.js\");\n"
            )
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads(
                "const a = read(\"scripts\", `future-${name}.sh`);\n"
            )
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads(
                "const a = read(\"scripts\", \"future-smoke.sh\" + suffix);\n"
            )
        self.assertEqual(
            _extract_readme_claims_read_targets(
                "{ file: 'README.md' }, { file: \"README.ja.md\" }"
            ),
            ["README.ja.md", "README.md"],
        )
        with self.assertRaises(AssertionError):
            _extract_readme_claims_read_targets("const claims = [];")

    def test_script_read_derivation_fails_closed_on_non_literal_first_arg(self):
        # 回归锁(round-12 review):变量/模板串首参的 read(…) 主正则看不见,
        # 派生结果却因其他字面量读取仍非空——新增读取静默逃出路由锁(经变异
        # 验证 fail-open)。首参非引号字面量必须抛错;真实测试源(全部字面量
        # 首参)必须照常派生。round-14 评审残余:quote 打头的拼接首参骗得过
        # 开头引号检查,同样必须抛错。
        contract_test = (
            ROOT
            / "pinvou3-app/tests/connector_online_install_contract.test.js"
        ).read_text(encoding="utf-8")
        self.assertIn(
            "pinvou3-app/scripts/dingtalk-smoke.sh",
            _extract_install_contract_script_reads(contract_test),
        )
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads(
                "const dir = 'scripts';\n"
                "const a = read(dir, 'future-smoke.sh');\n"
                "const b = read(\"scripts\", \"tauri\", \"build.js\");\n"
            )
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads(
                "const a = read(`scripts`, \"future-smoke.sh\");\n"
            )
        with self.assertRaises(AssertionError):
            _extract_install_contract_script_reads(
                "const a = read(\"scr\" + \"ipts\", \"future-smoke.sh\");\n"
                "const b = read(\"scripts\", \"tauri\", \"build.js\");\n"
            )

    def test_readme_claims_derivation_covers_template_literal_rows(self):
        # 回归锁(round-12 review):claims 行的模板字面量值此前派生不出(引号类
        # 不含反引号),计算值行静默不可见——新增 README 读取会逃出路由锁。
        # 模板字面量现在被接受;计算值(非字面量)必须抛错而非静默跳过。
        self.assertEqual(
            _extract_readme_claims_read_targets(
                "{ file: `README.de.md` }, { file: \"README.md\" }"
            ),
            ["README.de.md", "README.md"],
        )
        with self.assertRaises(AssertionError):
            _extract_readme_claims_read_targets(
                "{ file: readmeFor('de') }, { file: \"README.md\" }"
            )
        # 回归锁(round-13 评审 P3):值表达式只查开头引号会放过 quote 打头的
        # 拼接/插值——主正则把表达式切成错误目标(fail-open)。完整字面量检查
        # 下必须抛错;模板串含 ${…} 插值同样算计算值,必须抛错。
        with self.assertRaises(AssertionError):
            _extract_readme_claims_read_targets(
                "{ file: 'README' + suffix + '.md' }, { file: \"README.md\" }"
            )
        with self.assertRaises(AssertionError):
            _extract_readme_claims_read_targets(
                "{ file: `README.${lang}.md` }, { file: \"README.md\" }"
            )

    def test_contract_target_derivation_covers_double_quoted_reads(self):
        # 回归锁:派生正则此前只匹配单引号形式,双引号的
        # `read("src-tauri", ...)` 会整体绕过上面的路由锁(经变异验证)。
        # 对派生函数喂最小 fixture:双引号的单文件与整目录目标都必须被
        # 解析出来,且不被缺少该条目的 frontend filter 覆盖——即未来出现
        # 未路由的双引号读取时,路由锁必定失败而不是静默通过。
        fixture = (
            "const direct = read(\"src-tauri\", \"src\", \"features\", "
            "\"future_feature\", \"mod.rs\");\n"
            "const dir = path.join(here, \"..\", \"src-tauri\", \"src\", "
            "\"features\", \"future_module\");\n"
        )
        targets = _extract_contract_read_targets(fixture)
        self.assertIn(
            "pinvou3-app/src-tauri/src/features/future_feature/mod.rs",
            targets,
            "双引号 read 目标必须被派生出来(单引号正则 fail-open 回归)",
        )
        self.assertIn(
            "pinvou3-app/src-tauri/src/features/future_module/**",
            targets,
            "双引号 path.join 整目录目标必须被派生出来",
        )
        unrouted_filter = ["pinvou3-app/src-tauri/src/lib.rs"]
        for target in targets:
            self.assertFalse(
                _is_covered_by_trigger(target, unrouted_filter),
                f"未路由的双引号读取 {target} 不应被无关 filter 覆盖",
            )

    def test_path_extractor_sees_trailing_comment_entries(self):
        # Round-41 review M8 回归锁:行尾同列注释曾让整条条目对提取器
        # 不可见——`- '!pinvou-cli/**' # trim scope` 对 dorny 是一条真实
        # 排除项,而旧提取器要求行以引号收尾,于是 cli_rust 的可达性、
        # 必需成员与 workflow 排除 pin 全部被同一条目绕过(经变异验证,
        # 43 个测试全绿)。引号闭包正则必须把带注释的条目原样解析出来,
        # 且引用形式却无法解析的形状必须让断言红掉而不是被静默忽略。
        block = (
            "          paths:\n"
            "            - 'pinvou-cli/**'\n"
            "            - '!pinvou-cli/docs/**' # trim the docs subtree\n"
            '            - "pinvou-cli/Cargo.lock"  # lock pin\n'
            "            - 'pinvou-cli/a#b/**' # hash inside the quotes is literal\n"
            # 行尾注释以撇号收尾:贪婪引号闭包曾把注释里的引号一并吞进
            # 路径,解析出一条 dorny 根本看不见的垃圾条目。
            "            - 'pinvou-cli/rename/**' # was 'pinvou-cli/old/**'\n"
        )
        entries = _extract_quoted_paths(block)
        self.assertEqual(
            entries,
            [
                "pinvou-cli/**",
                "!pinvou-cli/docs/**",
                "pinvou-cli/Cargo.lock",
                "pinvou-cli/a#b/**",
                "pinvou-cli/rename/**",
            ],
            "带行尾注释的条目必须被完整解析(dorny 看得见,提取器也必须看得见)",
        )
        with self.assertRaises(AssertionError):
            # 引用形式但引号在本行不闭合:该行对 YAML 是坏的,对旧提取器
            # 是"静默忽略",对现在必须红。
            _extract_quoted_paths("            - 'pinvou-cli/unclosed\n")

    def test_path_extractor_fails_closed_on_folded_scalar_and_bare_entries(self):
        # Round-51 review 回归锁:折叠标量(`- >-` + 缩进文本)与裸词条目
        # (`- pinvou-cli/**`)对 dorny 都是真实的过滤条目(dorny 把 filters 块
        # 重新按 YAML 解析),旧提取器却对"不是引用形式"的列表行静默忽略——
        # 一条折叠标量的 `!pinvou-cli/**` 排除即可让全部 CLI 腿静默跳过,
        # 而下方所有基于提取结果的 pin 全绿(经变异验证)。tight 模式(默认)
        # 下这类行必须让断言红掉,而不是被吞掉。
        folded = (
            "          paths:\n"
            "            - 'pinvou-cli/**'\n"
            "            - >-\n"
            "              !pinvou-cli/**\n"
        )
        with self.assertRaises(AssertionError):
            _extract_quoted_paths(folded)
        bare = (
            "          paths:\n"
            "            - 'pinvou-cli/**'\n"
            "            - !pinvou3-app/src-tauri/**\n"
        )
        with self.assertRaises(AssertionError):
            _extract_quoted_paths(bare)
        # 逃生门(tight=False)已删除:它是零生产调用方的死参数,却给
        # "提取器看不见 → 下方全部 pin 可绕过"留了一扇门。作业步骤行
        # (`- name:`、`- uses:`)等非引号条目形状一律 fail-closed;覆盖
        # 整个 job/文件的调用方必须先把这些行排除在切片之外。
        whole_job = (
            "    needs: changes\n"
            "    steps:\n"
            "      - name: Cargo cache\n"
            "        uses: Swatinem/rust-cache@v2\n"
        )
        with self.assertRaises(AssertionError):
            _extract_quoted_paths(whole_job)
        # 条目行缩进不限:更深缩进的折叠标量排除同样必须红。
        deep_folded = "            - >-\n                !pinvou-cli/docs/**\n"
        with self.assertRaises(AssertionError):
            _extract_quoted_paths(deep_folded)

    def test_trigger_coverage_respects_exclusions(self):
        # dorny/paths-filter(some-with-excludes)的语义是"至少一条正向
        # pattern 命中且没有任何 `!` 排除条目命中"。此前
        # _is_covered_by_trigger 忽略排除条目:frontend 组若新增排除,
        # 路由锁会虚报覆盖而 CI 实际不触发该门禁。
        positive = ["pinvou3-app/src-tauri/src/features/**"]
        self.assertTrue(
            _is_covered_by_trigger(
                "pinvou3-app/src-tauri/src/features/assistant/engine.rs",
                positive,
            )
        )
        with_exclude = positive + [
            "!pinvou3-app/src-tauri/src/features/assistant/**"
        ]
        self.assertFalse(
            _is_covered_by_trigger(
                "pinvou3-app/src-tauri/src/features/assistant/engine.rs",
                with_exclude,
            ),
            "正向命中但被 `!` 排除条目命中的路径不得视为覆盖",
        )
        # 排除只作用于其命中范围,同组其余路径仍被覆盖。
        self.assertTrue(
            _is_covered_by_trigger(
                "pinvou3-app/src-tauri/src/features/sessions/mode_state.rs",
                with_exclude,
            )
        )
        # 精确条目形式的排除同样生效。
        exact_exclude = [
            "pinvou3-app/src-tauri/src/lib.rs",
            "!pinvou3-app/src-tauri/src/lib.rs",
        ]
        self.assertFalse(
            _is_covered_by_trigger(
                "pinvou3-app/src-tauri/src/lib.rs", exact_exclude
            )
        )
        # 只有排除条目、没有任何正向 pattern 时不得视为覆盖。
        self.assertFalse(
            _is_covered_by_trigger(
                "pinvou3-app/src-tauri/src/lib.rs",
                ["!pinvou3-app/src-tauri/src/lib.rs"],
            )
        )

    def test_merge_queue_uses_real_path_filtering_and_product_gates(self):
        changes = _changes_block(self.pr_workflow)
        self.assertIn("uses: dorny/paths-filter@v4", changes)
        self.assertIn(
            "github.event_name == 'merge_group'",
            changes,
        )
        for output in (
            "rust_code",
            "rust_dependencies",
            "rust_full",
            "cli_rust",
            "cli_dependencies",
            "knowledge_rust",
            "knowledge_dependencies",
            "release_contract",
            "pet",
            "frontend",
            "relay",
            "acp_runtime",
            "windows_codex",
            "bundle_chain",
        ):
            self.assertIn(
                f"{output}: ${{{{ steps.filter.outputs.{output} }}}}",
                changes,
            )
        self.assertIn(
            "- 'pinvou3-app/run-dev.sh'",
            changes,
            "开发启动入口变化必须触发 ACP Runtime 契约检查",
        )

        required_gate = self._required_gate()
        self.assertNotIn("完整门禁已在 PR 入队前验证", required_gate)
        self.assertIn("Merge Queue 基础检查失败", required_gate)

    def test_standalone_knowledge_crate_has_its_own_required_gate(self):
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        self.assertIn("knowledge_rust:", changes)
        self.assertIn("knowledge_dependencies:", changes)
        knowledge_paths = changes.split(
            "            knowledge_rust:", maxsplit=1
        )[1].split("            knowledge_dependencies:", maxsplit=1)[0]
        self.assertIn("- 'pinvou-knowledge/**/*.rs'", knowledge_paths)
        self.assertIn("- 'pinvou-knowledge/deploy/**'", knowledge_paths)
        # Round-51 review: the knowledge-rust alignment step declares
        # pinvou-knowledge/rust-toolchain.toml the single source of truth for
        # the toolchain it resolves, yet the file was routed by no filter
        # group (rust_full routes only the app twin under src-tauri), so a
        # version-bump-only PR skipped the job that aligns to it. Membership
        # is pinned in the same style as the entries above.
        self.assertIn(
            "- 'pinvou-knowledge/rust-toolchain.toml'",
            knowledge_paths,
        )

        knowledge = _without_yaml_comments(
            _extract_job_block(self.pr_workflow, "knowledge-rust")
        )
        self.assertIn("needs.changes.outputs.knowledge_rust == 'true'", knowledge)
        self.assertIn(
            "cargo fmt --manifest-path pinvou-knowledge/Cargo.toml -- --check",
            knowledge,
        )
        self.assertIn(
            "cargo clippy --manifest-path pinvou-knowledge/Cargo.toml --all-targets --all-features --no-deps",
            knowledge,
        )
        # The -D-warnings hard gate must stay in this job (single shared
        # cache); rust-lint must not compile the workspace a second time.
        self.assertIn(
            "cargo clippy --manifest-path pinvou-knowledge/Cargo.toml --lib --bins --no-deps --features server --locked -- -D warnings",
            knowledge,
        )
        # Round-52 review: that step's `if` was unpinned — flipping it to a
        # draft-gated (or constant-false) expression silently skips the
        # -D-warnings clippy on PRs while the command pin above stays
        # green. Pin the name+`if` pair end-anchored (trailing newline),
        # the same pattern as the cli-test step pins.
        self.assertIn(
            "- name: cargo clippy (hard gate, lib/bins/tests + server)\n"
            "        if: ${{ github.event_name != 'pull_request' || "
            "github.event.pull_request.draft == false }}\n",
            knowledge,
            "the -D-warnings hard-gate step's routing drifted; an `if` "
            "rewritten to never fire skips the clippy hard gate on PRs "
            "while the run-command pins stay green",
        )
        self.assertNotIn("cargo clippy pinvou-knowledge", self.pr_workflow)
        self.assertIn(
            "cargo test --manifest-path pinvou-knowledge/Cargo.toml --all-features",
            knowledge,
        )
        self.assertIn("bash -n pinvou-knowledge/deploy/install.sh", knowledge)
        self.assertIn(
            "needs.changes.outputs.knowledge_dependencies == 'true'",
            knowledge,
        )
        self.assertIn("--manifest-path pinvou-knowledge/Cargo.toml", knowledge)

        required_gate = self._required_gate()
        self.assertIn("- knowledge-rust", required_gate)
        self.assertIn('"knowledge-rust:$KNOWLEDGE_RUST_RESULT"', required_gate)

    def test_fast_gate_actionlint_is_pinned_and_checksum_verified(self):
        fast_gate = self.pr_workflow.split("\n  fast-gate:", maxsplit=1)[1].split(
            "\n  frontend-test:", maxsplit=1
        )[0]
        step = fast_gate.split(
            "- name: workflow lint (actionlint)", maxsplit=1
        )[1].split("\n      - name:", maxsplit=1)[0]
        # The release artifact is fetched from the pinned tag and verified
        # against the release checksums.txt digest. Executing an installer
        # fetched from a mutable ref (e.g. raw.githubusercontent .../main/)
        # would let third-party code drift under a green gate.
        self.assertIn(
            "https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz",
            step,
        )
        self.assertIn(
            "8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8  actionlint.tar.gz",
            step,
        )
        self.assertIn("| sha256sum --check -", step)
        self.assertNotIn("download-actionlint.bash", step)

    def test_fast_gate_runner_line_is_pinned(self):
        # Round-47 review: this one line is the ONLY place the gate-policy
        # suite itself executes in CI. Deleting it (or narrowing the `-p`
        # pattern) disarms every pin in this file while each test stays
        # green wherever it still happens to run — so the runner is pinned
        # by its exact command here, making the rest of the suite
        # load-bearing instead of decorative.
        fast_gate = self.pr_workflow.split("\n  fast-gate:", maxsplit=1)[1].split(
            "\n  frontend-test:", maxsplit=1
        )[0]
        self.assertIn(
            "python3 -m unittest discover -s scripts/tests -p 'test_*.py'",
            fast_gate,
            "the gate-policy suite's only CI runner must not be deletable in "
            "silence",
        )

    def assert_run_filtered_filter(self, steps, package, filter, msg=None):
        """Round-50 review: pin a run_filtered invocation's filter token
        EXACTLY. The old substring assertIn stayed green under a renamed
        filter (the old text remained a substring of the mutated line);
        this asserts a run_filtered line naming `-p <package>` exists AND
        ends with `--locked <filter>` as its final token, so a rename —
        or a deletion — fails the policy suite."""
        lines = [
            line.strip()
            for line in steps.splitlines()
            if line.strip().startswith("run_filtered test") and f"-p {package} " in line
        ]
        matches = [line for line in lines if line.endswith(f"--locked {filter}")]
        # The selection above is itself the exact-token check: a line only
        # lands in `matches` when `--locked <filter>` is its FINAL text, so a
        # renamed (or deleted) filter fails the assertTrue — no separate
        # re-assertion of the same property is needed.
        self.assertTrue(
            matches,
            msg or f"no run_filtered line pins -p {package} --locked {filter}",
        )

    def _required_gate(self, text=None):
        # Split off everything from the required-gate job onward. Required-
        # gate's display `name:` is the branch-protection check name; the
        # suite locates the job only by its YAML key, so a display-name
        # rename would silently orphan the required check. Pin it in every
        # test that asserts on this block. `text` lets the comment-stripped
        # body variants reuse the same split and the same name pin.
        required_gate = (self.pr_workflow if text is None else text).split(
            "\n  required-gate:", maxsplit=1
        )[1]
        self.assertIn("name: required-gate", required_gate)
        return required_gate

    def assert_required_gate_wiring(self, job, result_env):
        """断言 required-gate 对单个 leg 的三重接线:needs 条目、`<JOB>_RESULT:`
        env 回填、汇总循环条目。评论剥离后断言:只活在注释里的同名行不满足接线。
        """
        required_gate = self._required_gate(_without_yaml_comments(self.pr_workflow))
        self.assertIn(
            f"- {job}",
            required_gate,
            f"{job} must stay in required-gate's needs list: without "
            "the wire the gate cannot consume the leg at all",
        )
        self.assertIn(
            f"{result_env}: ${{{{ needs.{job}.result }}}}",
            required_gate,
            f"{job}'s result must be backfilled into required-gate's "
            "summary env; a dropped line orphans the loop entry",
        )
        self.assertIn(
            f'"{job}:${result_env}"',
            required_gate,
            f"{job} must enter the failure loop "
            "(success|skipped accepted so path-filtered skips do "
            "not false-fail)",
        )

    def test_cli_crate_has_its_own_required_gate(self):
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        self.assertIn("cli_rust:", changes)
        cli_paths = changes.split("            cli_rust:", maxsplit=1)[1].split(
            "            knowledge_rust:", maxsplit=1
        )[0]
        # Round-42 review: membership pins assert against the EXTRACTOR's
        # parsed entries, not the raw slice — a trailing comment quoting the
        # same path (`# was '- 'pinvou-cli/**/Cargo.lock''`) satisfied the
        # raw assertIn while the extractor (and dorny) saw no entry, so a
        # deleted entry kept every pin green. The extractor also fails
        # closed on unrecognized quoting shapes.
        cli_rust_entries_probe = _extract_quoted_paths(cli_paths)

        def assert_extracted_entry(entry: str, message: str) -> None:
            self.assertIn(entry, cli_rust_entries_probe, message)

        assert_extracted_entry(
            "pinvou-cli/**/*.rs",
            "cli_rust must match the real crate directory (pinvou-cli)",
        )
        assert_extracted_entry("pinvou-cli/**/Cargo.toml", "cli_rust must route the Cargo.toml set")
        assert_extracted_entry(
            "pinvou-cli/**/Cargo.lock",
            "every CLI leg builds --locked, so a lockfile-only change (a "
            "dependency bump, a resolver rewrite) changes exactly what they "
            "compile; without this entry such a PR skips cli-test, "
            "windows-rust-test AND macos-cli-check and required-gate passes "
            "on 'skipped'",
        )
        # Round-28: the CLI's remaining build inputs are routed like its
        # sources. .cargo/config.toml feeds EVERY CLI build (a resolver,
        # target, or rustflags change compiles differently everywhere), and
        # build.rs embeds the exe manifest into the Windows binary.
        assert_extracted_entry(
            "pinvou-cli/.cargo/**",
            "cli_rust must route pinvou-cli/.cargo: config.toml changes what "
            "every CLI leg compiles; without this entry such a PR skips "
            "cli-test, cli-lint, windows-rust-test AND macos-cli-check on "
            "'skipped'",
        )
        assert_extracted_entry(
            "pinvou-cli/**/*.manifest",
            "cli_rust must route the exe manifest: build.rs embeds it into "
            "the Windows binary, and without this entry a manifest-only PR "
            "runs no CLI leg at all",
        )
        # Round-47 review: cli-test and cli-lint (the Linux CLI legs)
        # execute this setup script; routed only via rust_code, a
        # script-only PR reached the post-merge push before any CLI leg
        # could catch a break.
        assert_extracted_entry(
            "scripts/ci-libpipewire-build.sh",
            "the PipeWire prefix build is a setup step of the Linux CLI "
            "legs; a script-only PR must trigger them",
        )
        assert_extracted_entry("CodeWhale", "cli_rust must route the foundation gitlink")
        # Round-38: every literal cli_rust filter entry must name a path that
        # EXISTS in the repository. The round-37 mcp-servers entry shipped as
        # `pinvoy3-app/...` (a typo), which no glob ever matches — the entry
        # was dead, the gap it claims to close stayed open, and this suite
        # pinned the dead spelling as if it were coverage. The reachability
        # sweep below (assert_group_paths_reachable, applied to cli_rust by
        # the group_bounds loop) keeps the pin from outliving the path again.
        self.assertTrue(cli_rust_entries_probe, "cli_rust paths 解析为空")
        # Round-40 review M4: cli_rust must route on POSITIVE entries only.
        # The filter runs with dorny's `predicate-quantifier: some-with-excludes`,
        # where one negated entry (`- '!pinvou-cli/**'`) makes cli_rust false
        # for every matching change — and rust_full does not cover CLI `.rs`
        # files, so a single added line would skip cli-test, cli-lint,
        # windows-rust-test and macos-cli-check for all CLI-only PRs while
        # required-gate passes on `skipped`. The extractor above now also
        # sees double-quoted entries, so the quote style cannot hide a
        # negation from this pin either. Exclusions belong in rust_full,
        # which owns them today (feedback/personas/pet).
        for entry in cli_rust_entries_probe:
            self.assertFalse(
                entry.startswith("!"),
                f"cli_rust must not carry negation entries (one '!...' line "
                f"silently disables every CLI gate): {entry}",
            )
        # Submodule gitlinks are not checked out everywhere this suite runs
        # (fast-gate needs no CodeWhale tree), so their existence is pinned
        # by .gitmodules instead of the working tree.
        submodule_paths = set()
        gitmodules = ROOT / ".gitmodules"
        if gitmodules.exists():
            for line in gitmodules.read_text(encoding="utf-8").splitlines():
                stripped = line.strip()
                if stripped.startswith("path = "):
                    submodule_paths.add(stripped[len("path = "):].strip())
        # The connector lock tables are compiled into the CLI with include_str!
        # from src-tauri/src/platform/connector_lock.rs, so editing or
        # deleting one is a CLI source change in all but name — and
        # macos-cli-check, the leg whose reason for existing is exactly those
        # per-target files, is the first thing skipped without this entry.
        # Round-43 review: these pins join the round-42 extractor discipline —
        # a raw `assertIn("- 'path'", slice)` is satisfied by a trailing
        # comment quoting the same path while dorny sees no entry, so the
        # deleted entry kept every pin green.
        assert_extracted_entry(
            "pinvou3-app/src-tauri/resources/platforms/**",
            "the connector lock tables are include_str!'d into the CLI; "
            "without this entry a lock-table PR runs no CLI leg at all",
        )
        # The wider include_str!/build.rs input class: build.rs reads four
        # bundle instruction files + deny_sensitive_paths.sh unconditionally
        # (panicking when absent) and native_installer.rs include_str!s the
        # dws LICENSE — a bundle-resource-only rename must not skip the CLI
        # legs any more than a lock-table edit does.
        assert_extracted_entry(
            "pinvou3-app/src-tauri/resources/common/bundle/**",
            "the bundle resources are build.rs/include_str! inputs of every "
            "pinvou3-tauri compile; without this entry a bundle-resource PR "
            "runs no CLI leg at all",
        )
        # Round-37 review: the remaining include_str! inputs of every CLI-leg
        # compile — mcp_catalog.rs embeds the APP-LEVEL mcp-servers tree (not
        # src-tauri/resources) and marketplace.rs embeds the plugin package
        # spec doc. `pub mod marketplace;` is unconditional, so a rename in
        # either must not skip every compile leg while required-gate passes
        # on skipped.
        assert_extracted_entry(
            "pinvou3-app/resources/mcp-servers/**",
            "mcp_catalog.rs include_str!s the app-level mcp-servers tree; "
            "without this entry an mcp-servers PR runs no CLI leg at all",
        )
        assert_extracted_entry(
            "docs/plugin-package-spec.md",
            "marketplace.rs include_str!s the plugin package spec; without "
            "this entry a spec-doc PR runs no CLI leg at all",
        )
        # Round-49 review: cli_contract.rs include_str!s the gaia benchmark
        # doc and asserts its level table, so a doc-only edit must run a CLI
        # leg. The routing entry alone cannot protect itself — this pin is
        # what makes deleting the entry fail the suite instead of silently
        # re-opening the skipped-legs hole the round-48 entry closed.
        assert_extracted_entry(
            "docs/gaia-benchmark.md",
            "cli_contract.rs include_str!s the gaia benchmark doc; without "
            "this entry a doc-only edit runs no CLI leg at all",
        )
        # The CLI path-depends on the app crate, so the leaf features that
        # rust_full exempts still gate through the CLI suite (a change confined
        # to features/feedback or features/personas would otherwise run NO rust
        # gate at all).
        assert_extracted_entry(
            "pinvou3-app/src-tauri/src/features/feedback/**",
            "feedback changes must gate through the CLI suite",
        )
        assert_extracted_entry(
            "pinvou3-app/src-tauri/src/features/personas/**",
            "personas changes must gate through the CLI suite",
        )
        assert_extracted_entry(
            "pinvou3-app/src-tauri/src/features/pet/**",
            "pet is exempted from rust_full like feedback/personas, so pet Rust "
            "changes must gate through the CLI suite too",
        )
        # platform/prefs defines the SavedModel schema the CLI reads and
        # writes (pinvou-cli path-depends on pinvou3-tauri and constructs
        # SavedModel literals). Today the CLI legs fire transitively via
        # rust_full for any src-tauri .rs change; the direct entry keeps the
        # CLI suite gating schema changes even if rust_full ever gains a
        # prefs exclusion like the leaf features above.
        assert_extracted_entry(
            "pinvou3-app/src-tauri/src/platform/prefs/**",
            "prefs schema changes must gate through the CLI suite (the CLI "
            "constructs SavedModel literals)",
        )
        # Policy: the workflow file itself is deliberately excluded from
        # cli_rust — workflow edits must not link the full-app test suites
        # (this test enforces that). cli-test changes are instead validated
        # by the next cli_rust PR / the merge queue. Extractor-based so a
        # trailing-comment-disguised ENTRY fails this pin (fail closed) the
        # same way a deleted one does.
        self.assertNotIn(
            ".github/workflows/pr-check.yml",
            cli_rust_entries_probe,
            "cli_rust must not include the workflow file: workflow edits must "
            "not link the full-app test suites",
        )

        # Round-40 review: the dir/**-rot class the cli_rust reachability
        # sweep closes is not cli_rust-specific. The same dead-spelling
        # shape in knowledge_rust or windows_codex silently skips the
        # knowledge and Windows codex legs for a change-set they own. The
        # same sweep runs over both groups (existence + dir/** prefix):
        # knowledge_rust gets an explicit call below because the
        # group_bounds pairs bound its neighbors (cli_rust,
        # knowledge_dependencies) instead of knowledge_rust itself, and
        # windows_codex rides the group_bounds list (round-51: its
        # standalone slice was folded into that sweep — same helper, and
        # its `private-runtimes/windows` gitlink resolves through the same
        # .gitmodules exemption the sweep applies).
        def assert_group_paths_reachable(group_block: str, group_name: str) -> None:
            entries = _extract_quoted_paths(group_block)
            self.assertTrue(entries, f"{group_name} paths 解析为空")
            for entry in entries:
                candidate = entry[1:] if entry.startswith("!") else entry
                if candidate.endswith("/**"):
                    # Round-39 review: the round-37 dead entry was exactly this
                    # shape (`pinvoy3-app/resources/mcp-servers/**` — a typo'd
                    # directory prefix), so the dir/** form must be reachability-
                    # checked too: the prefix directory must exist. The glob tail
                    # itself stays the paths-filter's business.
                    prefix = candidate[: -len("/**")]
                    self.assertTrue(
                        (ROOT / prefix).is_dir(),
                        f"{group_name} 过滤条目的目录前缀在仓库中不存在(死条目): {entry}",
                    )
                    continue
                if "*" in candidate:
                    # Glob metachars beyond the dir/** form are resolved by the
                    # paths-filter itself; only literal and dir/** entries can
                    # rot in a checkable way.
                    continue
                if candidate in submodule_paths:
                    continue
                self.assertTrue(
                    (ROOT / candidate).exists(),
                    f"{group_name} 过滤路径在仓库中不存在(死条目): {entry}",
                )

        knowledge_rust_paths = changes.split(
            "            knowledge_rust:", maxsplit=1
        )[1].split("            knowledge_dependencies:", maxsplit=1)[0]
        assert_group_paths_reachable(knowledge_rust_paths, "knowledge_rust")
        # Round-49 review: bundle_chain — the changes block's terminal group —
        # gets its own explicit sweep. The standalone windows_codex slice used
        # to split at `pet:` — a job declared BEFORE it — so the slice ran to
        # EOF and bundle_chain's coverage was an accident of that unbounded
        # sweep. Round-51 review: this explicit sweep is bounded at the next
        # job header (fast-gate) instead of running to EOF of the whole file,
        # so the slice stays a pure filter-entry list and the extractor's
        # fail-closed entry-shape check applies to it; a whole-file slice
        # would need the lenient extractor and could hide a folded-scalar
        # exclusion from this sweep.
        bundle_chain_paths = self.pr_workflow.split(
            "            bundle_chain:", maxsplit=1
        )[1].split("\n  fast-gate:", maxsplit=1)[0]
        assert_group_paths_reachable(bundle_chain_paths, "bundle_chain")

        # Round-42 review: the sweep now covers EVERY filter group in the
        # changes block, not just the three that originally motivated it —
        # a dead dir/** spelling in rust_code, release_contract, pet,
        # frontend, relay, acp_runtime, rust_full or the dependency groups
        # silently skipped the legs that group owns, exactly like the
        # round-37 pinvoy3-app class. Groups are split sequentially in
        # declaration order, so a NEW group appended without updating this
        # list still gets covered as long as it sits between two known
        # neighbors. Round-49 review: the terminal group's own entries are
        # swept explicitly to EOF (see bundle_chain above) instead of riding
        # the old unbounded windows_codex slice; a group appended after
        # bundle_chain is likewise inside that terminal sweep, but add its
        # pair here anyway so the reachability message names the right
        # group. The pairs mirror the workflow's order.
        group_bounds = [
            ("rust_code", "rust_dependencies"),
            ("rust_dependencies", "rust_full"),
            ("rust_full", "cli_rust"),
            ("cli_rust", "knowledge_rust"),
            ("knowledge_dependencies", "release_contract"),
            ("release_contract", "pet"),
            ("pet", "frontend"),
            ("frontend", "relay"),
            ("relay", "acp_runtime"),
            ("acp_runtime", "windows_codex"),
            ("windows_codex", "bundle_chain"),
        ]
        for group, next_group in group_bounds:
            block = changes.split(f"            {group}:", maxsplit=1)[1].split(
                f"            {next_group}:", maxsplit=1
            )[0]
            assert_group_paths_reachable(block, group)

        cli_test = _without_yaml_comments(
            _extract_job_block(self.pr_workflow, "cli-test")
        )
        self.assertIn("needs.changes.outputs.cli_rust == 'true'", cli_test)
        self.assertIn(
            "github.event.pull_request.draft == false",
            cli_test,
            "draft PRs must skip the heavy CLI leg like the other rust jobs",
        )
        self.assertIn("- name: Set up zram and swap", cli_test)
        self.assertIn("scripts/ci-memory-setup.sh", cli_test)
        self.assertIn(
            "cargo fmt --all --check --manifest-path pinvou-cli/Cargo.toml",
            cli_test,
            "pinvou-cli is a virtual workspace: plain --manifest-path fmt fails "
            "with 'Failed to find targets', --all is required",
        )
        self.assertIn(
            "cargo test --manifest-path pinvou-cli/Cargo.toml --locked --no-fail-fast",
            cli_test,
        )
        self.assertIn(
            "cargo test -p adapter-gaia --features test-support --locked --no-fail-fast",
            cli_test,
            "dataset_contract is required-features-gated and silently skipped by "
            "the workspace run; the gaia timeout pins live there",
        )
        # Round-47 review: the EXECUTION steps' `if` conditions are pinned as
        # name+`if` pairs. The run-command substrings above stay green if a
        # step's `if` flips or dies (e.g. `!= 'push'` → `false`), which would
        # make cli-test report success while running NO tests on PRs or in
        # the Merge Queue — the exact silent-skip class the windows phase
        # map's end-anchored pins close for the Windows leg.
        # Round-51 review: the pairs are END-ANCHORED — each pinned string
        # includes the line's trailing "\n" (the windows phase map uses the
        # regex `(?:\n|$)` for the same guarantee). A bare substring stayed
        # green when `&& false` (or a trailing comment) was appended to the
        # `if:` value, so a leg could skip its tests while the map/pin
        # reported it routed; the trailing newline makes any suffix mutation
        # fail the pin.
        self.assertIn(
            "- name: cargo test (all targets, no-fail-fast)\n"
            "        if: github.event_name != 'push'\n",
            cli_test,
        )
        self.assertIn(
            "- name: cargo compile check (push)\n"
            "        if: github.event_name == 'push'\n",
            cli_test,
        )
        self.assertIn(
            "- name: cargo test (adapter-gaia test-support)\n"
            "        if: github.event_name != 'push'\n",
            cli_test,
        )
        self.assertIn(
            "- name: cargo compile check (push, adapter-gaia test-support)\n"
            "        if: github.event_name == 'push'\n",
            cli_test,
        )
        self.assertIn("cache-targets: false", cli_test)

        # The Windows leg also compile-checks the pinvou-cli workspace: the
        # CLI's cfg(target_os = "windows") branches (exe/cmd shims, taskkill,
        # CREATE_NO_WINDOW) only type-check on a Windows runner, and cli_rust
        # must trigger that leg exactly like it triggers cli-test.
        windows_rust_test = _extract_job_block(
            self.pr_workflow, "windows-rust-test"
        )
        self.assertIn(
            "needs.changes.outputs.cli_rust == 'true'",
            windows_rust_test,
            "windows-rust-test must be triggered by cli_rust: its pinvou-cli "
            "compile check is the only Windows leg for CLI code",
        )
        windows_rust_steps = _without_yaml_comments(windows_rust_test)
        self.assertIn(
            "- name: pinvou-cli Windows compile check",
            windows_rust_steps,
        )
        self.assertIn(
            "cargo check --manifest-path pinvou-cli/Cargo.toml",
            windows_rust_steps,
        )
        self.assertIn("--workspace --all-targets --locked", windows_rust_steps)
        # The adapter-gaia test-support target compiles on the Windows leg:
        # required-features hide it from the workspace-wide steps above, and
        # deleting this step must fail the policy suite.
        self.assertIn(
            "-p adapter-gaia --features test-support --all-targets --locked",
            windows_rust_steps,
        )
        # Round-42 review: the pinvou-cli workspace's own cfg(windows) unit
        # tests EXECUTE here, filtered. Round-43 review: pin the STEP and all
        # three filters — deleting the step (or one filter) must fail the
        # policy suite instead of silently orphaning the Windows pins again
        # (the ACL filter's absence is exactly how a third cfg(windows) test
        # ended up running on no leg at all).
        self.assertIn(
            "- name: pinvou-cli Windows-gated unit tests",
            windows_rust_steps,
        )
        # Round-50 review: the filter pins below assert the run_filtered
        # line's FILTER TOKEN exactly (line-anchored, not substring): the
        # old bare assertIn stayed green when the yml-side filter was
        # RENAMED (the old text remained a substring of the mutated line),
        # so a renamed test orphaned the pin silently. The workflow's
        # runtime zero-match guard is the tripwire that fails the leg; this
        # pin holds the line itself.
        self.assert_run_filtered_filter(windows_rust_steps, "pinvou-cli", "windows_batch_tests")
        # Round-27 review (m10): the Windows leg gains the executed-count
        # guard the macOS leg grew in round-24 -- an #[ignore]d pin prints
        # "ok. 0 passed; N ignored" and used to pass silently here. The
        # macOS step's "same filtered-run pattern" comment is now true
        # again; pin the guard bodies so a deletion reverts the asymmetry.
        # Round-35 review: the src-tauri regression loop's guard carries
        # the IDENTICAL needle text, so the old whole-job assertIn was
        # satisfied by EITHER copy -- deleting either guard left the suite
        # green. Pin THIS step's copy inside its own step slice (the loop
        # pin holds the job-wide occurrence count) so each copy binds
        # individually.
        guard_steps = [
            step
            for step in re.split(r"\n      - name: ", windows_rust_steps)[1:]
            if "run_filtered() {" in step
        ]
        self.assertEqual(
            len(guard_steps),
            1,
            "exactly one step defines the run_filtered helper whose "
            "executed-count guard this pin binds",
        )
        self.assertIn(
            "^test result: ok\\. [1-9][0-9]* passed",
            guard_steps[0],
            "the pinvou-cli run_filtered executed-count guard keeps an "
            "#[ignore]d pin from passing the step silently (the round-23 "
            "review hole, closed symmetrically in round-27); this "
            "step-sliced pin must fail when THIS copy is deleted or its "
            "regex weakened",
        )
        self.assertIn(
            "filter '$*' executed 0 tests (an ignored-only run must not "
            "pass the guard)",
            guard_steps[0],
            "the pinvou-cli guard's failure wording is pinned inside THIS "
            "step's slice so the sibling loop guard cannot satisfy it",
        )
        self.assert_run_filtered_filter(
            windows_rust_steps,
            "adapter-gaia",
            "dataset_windows",
            "the dataset Windows symlink/reparse rejections must stay gated "
            "to this leg",
        )
        self.assert_run_filtered_filter(
            windows_rust_steps,
            "adapter-gaia",
            "fetch_windows_acl",
            "the Windows ACL privacy round-trip test must stay gated to this "
            "leg — it is the crate's only cfg(windows) ACL pin and ran on no "
            "leg before this filter existed",
        )
        # Round-47 review: the round-46 rebind case-fold filter is the one
        # run_filtered line the suite did NOT pin (all five siblings above
        # were pinned) — deleting the whole line passed the policy suite,
        # the exact silent-orphan failure mode this suite exists to catch.
        self.assert_run_filtered_filter(
            windows_rust_steps,
            "pinvou-cli",
            "rebind_nesting_rejection_folds_case_where_the_os_folds",
            "the rebind case-fold half executes only on this leg; deleting "
            "the filter must fail the suite like its siblings' pins",
        )
        # Round-53 review: the rebind no-op fold's Windows alias half is the
        # same orphan class — pin its run_filtered line so deleting the
        # filter cannot silently strand the cfg(windows) control on no leg.
        self.assert_run_filtered_filter(
            windows_rust_steps,
            "pinvou-cli",
            "rebind_noop_fold_still_collapses_windows_alias_spellings",
            "the rebind no-op fold's Windows alias half executes only on "
            "this leg; deleting the filter must fail the suite like its "
            "siblings' pins",
        )
        # Round-44 review: benchmark-core's cfg(windows) security pins (the
        # DPAPI fail-closed blob tests and the Windows ACL parse pin) ran on
        # NO leg either — `-p benchmark-core` appeared in no workflow, the
        # same orphan class the ACL filter's absence created. Pin both
        # module filters: deleting the step or one filter must fail the
        # policy suite instead of silently orphaning the pins again.
        self.assert_run_filtered_filter(
            windows_rust_steps,
            "benchmark-core",
            "private_prediction::tests::windows_",
        )
        self.assert_run_filtered_filter(
            windows_rust_steps,
            "benchmark-core",
            "windows_private_acl::tests::",
        )
        # The zero-match guard bodies are load-bearing — a renamed test must
        # FAIL the step, not pass silently — so pin them alongside the
        # filters they protect (round-44 review).
        self.assertIn("grep -qE 'running [1-9][0-9]* tests?'", windows_rust_steps)
        self.assertIn('grep -q "^test result: ok"', windows_rust_steps)
        self.assertIn(
            "a renamed test must not become a silent pass", windows_rust_steps
        )
        # Round-53 review (T-ci-2): the job-level routing is pinned verbatim
        # by GATE_JOB_LEVEL_IFS, but that pin cannot see a NEW step added
        # INSIDE the job. The Windows regression leg never runs on
        # merge_group (Merge Queue does not repeat it; Linux validates the
        # combined tree), so a step conditioned on that event would be dead
        # code that still shows green here — assert no step-level `if:`
        # references the event. The job-header chunk (job-level `if:`) is
        # excluded; folded `if: >-` continuations are folded in so the token
        # cannot hide past the `if:` line.
        for step in windows_rust_steps.split("\n      - name:")[1:]:
            step_lines = step.splitlines()
            ifs = [
                number
                for number, line in enumerate(step_lines)
                if re.match(r"^\s+if:", line)
            ]
            for start in ifs:
                condition = [step_lines[start]]
                if step_lines[start].strip().endswith(">-"):
                    for line in step_lines[start + 1:]:
                        if not line.strip() or len(line) - len(line.lstrip(" ")) <= 6:
                            break
                        condition.append(line.strip())
                self.assertNotIn(
                    "merge_group",
                    "\n".join(condition),
                    "windows-rust-test steps must not be conditioned on "
                    "merge_group: the Windows regression leg never runs on "
                    "that event (Linux validates the combined tree), so the "
                    "step would be silently dead on every run",
                )

        # macOS-gated CLI code must type-check somewhere: cli-test is
        # ubuntu-only, so the dedicated macos-cli-check leg mirrors the
        # Windows compile check and gates through required-gate. It runs for
        # ready cli_rust/rust_full PRs, the matching Merge Queue combined tree
        # (green-alone PRs can still combine into a macOS-only compile break),
        # and main push (cumulative); see
        # test_gate_job_level_ifs_are_pinned_verbatim.
        macos_cli = _extract_job_block(self.pr_workflow, "macos-cli-check")
        # Round-46 review: the needs wire stays pinned here too, so a
        # bypass of the wiring test cannot silently drop it.
        self.assertIn("needs: changes", macos_cli)
        self.assertIn("runs-on: macos-15", macos_cli)
        self.assertIn(
            "needs.changes.outputs.cli_rust == 'true'",
            macos_cli,
            "macos-cli-check must use the same cli_rust trigger as cli-test",
        )
        self.assertIn(
            "needs.changes.outputs.rust_full == 'true'",
            macos_cli,
            "macos-cli-check must cover rust_full like cli-test does",
        )
        self.assertIn(
            "github.event.pull_request.draft == false",
            macos_cli,
            "draft PRs must skip the macOS compile leg like the other rust jobs",
        )
        macos_cli_steps = _without_yaml_comments(macos_cli)
        self.assertIn(
            "- name: pinvou-cli macOS compile check",
            macos_cli_steps,
        )
        self.assertIn(
            "cargo check --manifest-path pinvou-cli/Cargo.toml",
            macos_cli_steps,
        )
        self.assertIn("--workspace --all-targets --locked", macos_cli_steps)
        # Mirror of the Windows pin: the adapter-gaia test-support target is
        # invisible to required-features-filtered workspace steps, so the
        # dedicated compile step must stay pinned.
        self.assertIn(
            "-p adapter-gaia --features test-support --all-targets --locked",
            macos_cli_steps,
        )
        self.assertIn(
            "rustup show active-toolchain",
            macos_cli_steps,
            "the macOS leg must run the toolchain pinned by rust-toolchain.toml",
        )
        # Round-24 review (m6): the macOS-gated alias-flag pin step compiles
        # and executes on no other leg, so deleting the whole step fails no
        # test and silently reverts the leg to compile-only - the exact
        # orphan class the benchmark-core filter pins above close for the
        # Windows leg. Pin the step, its filter, and the three guard bodies
        # (zero-match, ok-result, executed-count) so a deletion or guard
        # swap fails this policy suite.
        self.assertIn(
            "- name: pinvou-cli macOS-gated unit tests",
            macos_cli_steps,
        )
        # Round-28 review MINOR-6a (translated, round-29): the filter used a bare assertIn —
        # the suite's own assert_run_filtered_filter helper (Round-50, exact end-of-line
        # token pin) exists precisely for the coordinated test-name+filter rename keeping
        # the old text green as a line substring; all seven Windows filters already go
        # through the helper, this one joins the same caliber.
        self.assert_run_filtered_filter(
            macos_cli_steps,
            "pinvou-cli",
            "system_prefix_hits_run_through_the_production_alias_flag",
        )
        self.assertIn("grep -qE 'running [1-9][0-9]* tests?'", macos_cli_steps)
        self.assertIn('grep -q "^test result: ok"', macos_cli_steps)
        self.assertIn(
            "a renamed test must not become a silent pass", macos_cli_steps
        )
        self.assertIn(
            "^test result: ok\\. [1-9][0-9]* passed",
            macos_cli_steps,
            "the executed-count guard keeps an #[ignore]d pin from passing "
            "the step silently (the round-23 review hole)",
        )

        required_gate = self._required_gate()
        self.assertIn("- cli-test", required_gate)
        self.assertIn('"cli-test:$CLI_TEST_RESULT"', required_gate)
        self.assert_required_gate_wiring("macos-cli-check", "MACOS_CLI_RESULT")

    def test_cli_lint_tauri_deps_stay_identical_with_cli_test(self):
        # Round-45 review: cli-test and cli-lint carry the same "Install Tauri
        # Linux system dependencies" setup (the workspaces are identical: the
        # CLI compiles pinvou3-tauri as a path dependency, so both legs need
        # the same system libraries). A package fixed or added in one leg only
        # hides which entries are load-bearing. The blocks are deliberately
        # NOT deduplicated into a composite action — the structural pins above
        # read this workflow's literal text — so this pin holds the copies
        # equal instead. Prose comments may differ between the jobs; the
        # executable lines may not.
        marker = "- name: Install Tauri Linux system dependencies"

        def tauri_dep_stanza(job):
            job_text = self.pr_workflow.split(f"\n  {job}:", maxsplit=1)[1]
            _, _, rest = job_text.partition(marker)
            if not rest:
                raise AssertionError(
                    f"{job} no longer carries the {marker!r} step the "
                    "cli-test/cli-lint parity pin needs"
                )
            return _without_yaml_comments(
                marker + rest.split("- name: Build PipeWire", maxsplit=1)[0]
            )

        self.assertEqual(
            tauri_dep_stanza("cli-test"),
            tauri_dep_stanza("cli-lint"),
            "the Tauri Linux system-dependency setup must stay identical "
            "between cli-test and cli-lint: an entry that drifts in one leg "
            "silently hides which packages are load-bearing",
        )

    def test_macos_cli_check_configures_the_sibling_restorable_cache(self):
        # Round-17 close-out, fixed in round 18: the job header claimed "no
        # macOS cache exists in this workflow that a refs/pull/N/merge run
        # could restore", which was false — macos-rust-check configures
        # exactly one, saved only on main, restorable by every PR through
        # rust-cache's prefix fallback (the workflow header's own documented
        # warm-cache design). This leg must keep that restorable treatment:
        # it is the long pole of the serialized macOS runner queue and every
        # uncached run pays a cold compile of the whole workspace.
        macos_cli = _extract_job_block(self.pr_workflow, "macos-cli-check")
        self.assertIn("runs-on: macos-15", macos_cli)
        cache_step = _without_yaml_comments(macos_cli).split(
            "- name: Cargo cache", maxsplit=1
        )[1].split("- name: pinvou-cli macOS compile check", maxsplit=1)[0]
        self.assertIn("uses: Swatinem/rust-cache@v2", cache_step)
        self.assertIn("workspaces: pinvou-cli", cache_step)
        self.assertIn("shared-key: macos-cli-check", cache_step)
        self.assertIn(
            "save-if: ${{ github.ref == 'refs/heads/main' }}",
            cache_step,
            "PR-side runs must stay read-only on the 10GB quota; main is the "
            "sole writer of every warm cache in this workflow (same policy as "
            "macos-rust-check and cli-test)",
        )
        # The sibling-policy half of the round-18 decision, pinned so a future
        # "consolidation" cannot silently alias the keys: macOS artifacts are
        # not interchangeable with the Linux legs' (cli-test compiles the same
        # workspace but its cache is ~/.cargo-only under the standing incident
        # directive, and clippy artifacts differ from rustc ones anyway).
        self.assertNotIn("shared-key: macos-rust-check", cache_step)
        self.assertNotIn("shared-key: cli-test", cache_step)
        # Unlike the Linux legs this cache keeps the target directory: the
        # cache-targets: false directive exists because RESTORED target/
        # entries that needed linking took runners down, and a check-only leg
        # links nothing (rmeta-size artifacts). Regressing to false would
        # silently re-introduce the cold compile this round removed.
        self.assertNotIn("cache-targets:", cache_step)

    def test_cli_lint_job_is_wired_into_required_gate(self):
        # Round-18 review §3: "The CI leg doesn't lint the CLI" — no clippy on
        # any lane for ~50k lines while the src-tauri [lints] bans do not
        # apply to the pinvou-cli workspace. The new lint leg must satisfy the
        # same three-wiring rule as every other gate job (needs entry, env
        # backfill, summary-loop entry); removing the job or unwiring it from
        # required-gate must turn this suite red.
        body = _without_yaml_comments(self.pr_workflow)
        cli_lint = _extract_job_block(body, "cli-lint")
        self.assertIn("needs: changes", cli_lint)
        self.assertIn("runs-on: ubuntu-22.04", cli_lint)
        # The trigger set must mirror cli-test exactly: main push (cumulative,
        # paths-filter independent), the Merge Queue combined tree gated by
        # cli_rust/rust_full, and ready non-draft PRs (drafts skip the heavy
        # leg). That routing lives entirely in the job-level `if:`, which is
        # pinned verbatim by GATE_JOB_LEVEL_IFS["cli-lint"] — any appended
        # `&& false`, deleted branch, or flipped draft gate fails there, so
        # this test keeps only the non-if wiring and command pins.
        # Fail-closed on compile errors and nothing else may soften it: the
        # warn-visible clippy policy (debt cleanup pending the [lints] table,
        # see the job comment) must never grow a bypass here.
        self.assertNotIn("continue-on-error", cli_lint)
        self.assertIn("components: clippy", cli_lint)
        self.assertIn(
            "cargo clippy --manifest-path pinvou-cli/Cargo.toml",
            cli_lint,
            "the CLI lint leg must run clippy via the same --manifest-path "
            "convention as every other CLI leg",
        )
        # --all-targets: tests are linted too; --no-deps: dependencies and the
        # CodeWhale submodule are never linted; --locked like every CLI build.
        self.assertIn("--workspace --all-targets --no-deps --locked", cli_lint)
        # Round-27 review: the warn-visible clippy policy can be defeated by
        # APPENDING lint suppressions after the pinned prefix (`-- -A
        # clippy::all`, `--cap-lints`, a RUSTFLAGS export in the same step).
        # Substring asserts above cannot see an appended tail, so pin the
        # absence of the known bypasses explicitly.
        self.assertNotIn("-A clippy", cli_lint)
        self.assertNotIn("-Aclippy", cli_lint)
        self.assertNotIn("--allow clippy", cli_lint)
        self.assertNotIn("--cap-lints", cli_lint)
        self.assertNotIn("RUSTFLAGS", cli_lint)
        # The featureless build (product-backend off) is exercised nowhere
        # else — cargo test always runs default features — so without this
        # check step the `#[cfg(not(feature = "product-backend"))]` refusal
        # arms in the cli crate could rot silently.
        self.assertIn(
            "cargo check --manifest-path pinvou-cli/Cargo.toml",
            cli_lint,
        )
        self.assertIn(
            "--workspace --all-targets --no-default-features --locked",
            cli_lint,
            "cli-lint must keep compiling the featureless build — lib, bins, "
            "and test targets alike — so the product-backend-off cfg arms "
            "cannot rot silently",
        )
        # Round-42 review: the substring pin above is satisfied by an
        # APPENDED feature toggle — `--no-default-features --features
        # product-backend` keeps the pinned text while compiling the
        # feature-on config, silently un-guarding the refusal arms. Pin the
        # absence of the re-enable on the featureless step.
        # Round-48 review: the steps are folded (`>-`) multi-line run blocks,
        # and the per-LINE check below let the toggle hide on a DIFFERENT
        # line of the same command (cargo accepts `--features` alongside
        # `--no-default-features`), satisfying every assertion while
        # compiling the feature-on config. Fold each run block into one
        # string first; the message keeps the whole block for diagnosis.
        # Round-49 review: the original fold pattern hard-coded a 12-space
        # continuation indent and matched ZERO blocks in this workflow,
        # silently degrading every run to the per-line fallback. The pattern
        # now captures the first continuation line's indent and requires the
        # block's remaining lines to share it, and the fold shape itself is
        # mandatory: a differently-shaped step must fail loudly here instead
        # of reviving the per-line blind spot.
        featureless_steps = [
            " ".join(block.split("\n"))
            for block, _indent in re.findall(
                r"run: >-\n(( +)[^\n]*\n?(?:\2[^\n]*\n?)*)", cli_lint
            )
            if "--no-default-features" in block
        ]
        self.assertTrue(
            featureless_steps,
            "the featureless check step must exist as a folded (>-) run "
            "block; update this pin if the step's YAML shape changes, the "
            "fold is what keeps a sibling-line `--features` toggle visible",
        )
        for block in featureless_steps:
            self.assertNotIn(
                "--features",
                block,
                # Round-43 review: this message interpolates the offending
                # text — without the f-prefix a real failure printed a
                # literal "{block}" instead of the step.
                "the featureless check must not re-enable features on the "
                "same invocation (on any line of the folded run block): "
                "`--no-default-features --features "
                "product-backend` satisfies the substring pin while "
                f"compiling the feature-on config: {block}",
            )
            # Round-51 review: cargo's short spelling of --features slipped
            # past the pin above — `-F product-backend` appended after
            # --locked compiled the feature-on config with every assertion
            # green (mutation-verified bypass). The featureless invocation
            # never legitimately contains `-F`, so one literal covers both
            # the space form and the adjacent `-F<feature>` spelling.
            self.assertNotIn(
                "-F",
                block,
                "the featureless check must not re-enable features via "
                "cargo's short flag (`-F<feature>`, space or adjacent "
                "form, on any line of the folded run block): "
                "`--no-default-features --locked -F product-backend` "
                "satisfies the --features pin while compiling the "
                f"feature-on config: {block}",
            )
        # Secondary net over any unfolded single-line invocation of the same
        # check (defense in depth; the folded assertion above is the
        # load-bearing one).
        for line in cli_lint.splitlines():
            if "--no-default-features" in line:
                self.assertNotIn(
                    "--features",
                    line,
                    "the featureless check must not re-enable features on "
                    f"the same line: {line}",
                )
        # Independent cache keyed to the compiler mode (clippy-driver
        # artifacts are not reusable by the rustc test compilers — same
        # parallel-job split as rust-lint vs rust-test).
        self.assertIn("shared-key: cli-lint", cli_lint)
        self.assertIn(
            "save-if: ${{ github.ref == 'refs/heads/main' }}",
            cli_lint,
        )

        self.assert_required_gate_wiring("cli-lint", "CLI_LINT_RESULT")

    def test_required_gate_accepts_only_success_or_skipped(self):
        # Round-28: the `case "$result" in success|skipped) ;;` line is the
        # ONE predicate deciding whether a failed leg blocks the gate — the
        # membership assertions above only pin loop ENTRIES. Widening the
        # pattern to a catch-all (`*) ;;` without failed=1, or adding
        # `failure` to the accepted set) would accept every failed gate
        # while every other test here stays green, so pin the exact
        # accepted set and forbid a bare catch-all accept.
        required_gate = self._required_gate(_without_yaml_comments(self.pr_workflow))
        self.assertIn(
            "success|skipped) ;;",
            required_gate,
            "the accepted set must stay exactly success|skipped",
        )
        self.assertNotIn(
            "*) ;;",
            required_gate,
            "a catch-all case arm would accept every failed gate result",
        )
        for soft in ("failure) ;;", "cancelled) ;;"):
            self.assertNotIn(
                soft,
                required_gate,
                f"{soft} in the accepted set would let a failed leg pass",
            )
        # The verdict line itself is the last thing that can be disarmed
        # (mutation-checked: `[[ "$failed" -eq 0 ]] || true` passed this
        # whole suite before this pin existed). The bare `[[ ]]` must stay
        # bare so a nonzero count fails the step.
        self.assertTrue(
            required_gate.rstrip().endswith('[[ "$failed" -eq 0 ]]'),
            "required-gate must end in the bare failed-count verdict",
        )
        for suffix in (
            "[[ \"$failed\" -eq 0 ]] || true",
            "[[ \"$failed\" -eq 0 ]] || :",
            "[[ \"$failed\" -eq 0 ]] || exit 0",
        ):
            self.assertNotIn(
                suffix,
                required_gate,
                "a swallowed verdict would accept every failed gate while "
                "every other test here stays green",
            )

    def test_no_job_level_continue_on_error_disarms_a_gate_job(self):
        # The workflow header states this policy in prose (no gate job
        # carries a job-level continue-on-error) with nothing enforcing it,
        # and it is the cheapest
        # fail-open vector in the file: a job-level `continue-on-error: true`
        # makes the job's own failure non-blocking AND makes
        # `needs.<job>.result` report `success`, so required-gate's
        # `success|skipped` loop accepts it. One line would silently disarm
        # cli-test, windows-rust-test, macos-cli-check or rust-test while the
        # required check stays green.
        #
        # Indentation is the discriminator: job keys sit at 4 spaces
        # (`  <job>:` + `    runs-on:`), step keys at 8 (`      - name:` +
        # `        continue-on-error:`). Comments are stripped first so the
        # header's prose and the "no continue-on-error" annotations on the
        # clippy gate do not count as settings.
        body = _without_yaml_comments(self.pr_workflow)
        job_level = []
        step_level = []
        for number, line in enumerate(body.splitlines(), start=1):
            if not line.strip().startswith("continue-on-error"):
                continue
            indent = len(line) - len(line.lstrip(" "))
            (job_level if indent <= 4 else step_level).append((number, line.strip()))
        self.assertEqual(
            job_level,
            [],
            "a job-level continue-on-error makes needs.<job>.result report "
            "'success' to required-gate, so the whole compile/test leg becomes "
            "advisory while the required check stays green",
        )
        # Exactly one legitimate use, and it is a STEP whose entire purpose is
        # to print an analysis it must not be able to fail the job with.
        self.assertEqual(
            len(step_level),
            1,
            "only the Windows PE import diagnostic may opt out of blocking; "
            f"found {len(step_level)} continue-on-error settings: {step_level}",
        )
        diagnostic_step = body.split(
            "- name: Windows 测试二进制导入诊断", maxsplit=1
        )[1].split("\n      - name:", maxsplit=1)[0]
        self.assertIn(
            "continue-on-error: true",
            diagnostic_step,
            "the single permitted continue-on-error must be the Windows PE "
            "import diagnostic step, not some other step that moved under it",
        )

    def test_gate_jobs_do_not_swallow_their_exit_status(self):
        # The companion fail-open vector to continue-on-error: appending
        # `|| true` (or `|| :`) to a gate command leaves the step, the job and
        # required-gate all green while the compiler or the test binary
        # actually failed. The workflow uses `|| echo "::warning::..."` for its
        # one genuinely best-effort step (ci-memory-setup), which is a
        # different and deliberate shape, so scanning the gate jobs for the
        # unconditional-success idioms has no false positives today.
        gate_jobs = (
            # Round-51 review: fast-gate RUNS this very suite, so an `|| true`
            # on its runner line (`python3 -m unittest discover ...`) disarms
            # every pin in this file while required-gate still requires
            # fast-gate — it must be scanned like any other gate job. Its one
            # ci-memory-setup line is covered by the same per-job `|| echo`
            # exemption as the other legs (verified: exactly one such line).
            "fast-gate",
            "rust-test",
            "rust-lint",
            "cli-test",
            "cli-lint",
            "windows-rust-test",
            "macos-rust-check",
            "macos-cli-check",
            "knowledge-rust",
        )
        for name in gate_jobs:
            block = _without_yaml_comments(_extract_job_block(self.pr_workflow, name))
            # main's #642 lld probe prints its probe errors with
            # `cat ... >&2 || true` inside the branch that then exits 1, so
            # the idiom there cannot mask a gate command's status. Excise
            # exactly that diagnostic line before the scan; every other
            # occurrence of the idioms below still fails the pin.
            block = "\n".join(
                line
                for line in block.splitlines()
                if 'cat "$probe/a.err" "$probe/b.err" >&2 || true' not in line
            )
            # Round-42 review: the `|| echo` scan exempts exactly ONE
            # documented best-effort step per job — the ci-memory-setup
            # (zram) invocation, whose failure legitimately warns instead of
            # failing the leg. The exemption is BY NAME: the excised line
            # must invoke the setup script, so a new `|| echo` on any other
            # line still fails the pin, and if the setup step is renamed the
            # exemption stops matching and its `|| echo` becomes a failure
            # that must be re-adjudicated.
            setup_lines = [
                line
                for line in block.splitlines()
                if "|| echo" in line and "ci-memory-" in line
            ]
            self.assertLessEqual(
                len(setup_lines),
                1,
                f"{name}: at most one ci-memory-setup line may carry `|| echo`",
            )
            block = "\n".join(
                line for line in block.splitlines() if line not in setup_lines
            )
            # Round-42 review: the workflow's own best-effort idiom
            # (`|| echo "::warning::…"`) belongs in this scan too — appended
            # to a gate command it turns any failure into a warning line and
            # a green step, exactly like `|| true`. Each gate command line
            # must not carry ANY `||` redirect of its exit status; the two
            # documented exceptions stay pinned to their own lines (the
            # lld-probe diagnostic above and the ci-memory-setup step, whose
            # name is asserted on main). Round-51 review: the statement-
            # separator coat of the same swallow (`cmd; true` reports the
            # last command's status) is scanned identically — audited
            # zero-for-zero against every gate job's real steps before being
            # added.
            for idiom in (
                "|| true",
                "|| :",
                "|| exit 0",
                "|| echo",
                "; true",
                "; :",
                "; exit 0",
            ):
                self.assertNotIn(
                    idiom,
                    block,
                    f"{name} must not swallow a command's exit status with "
                    f"'{idiom}': the leg would report success on a real "
                    "compile or test failure and required-gate would accept it",
                )
            # Round-52 review: the spaced scan above only matches the spaced
            # spellings, so the no-space swallow variants (`cmd||true`,
            # `cmd||:`, `cmd;true`, `cmd&&true` — same last-command-status
            # semantics, zero matches in every gate job today) slipped past
            # it. Scan them as regexes with no required space.
            for pattern in (r"\|\|true", r"\|\|:", r";true", r"&&true"):
                self.assertNotRegex(
                    block,
                    pattern,
                    f"{name} must not swallow a command's exit status with "
                    f"the no-space idiom /{pattern}/: the leg would report "
                    "success on a real compile or test failure and "
                    "required-gate would accept it",
                )
            # Round-53 review (T-ci-3): both scans above assume the idiom
            # sits on ONE line, but a folded `run: >-` block can split it
            # across the fold — `cargo ... --locked ||\n  true` folds back
            # to `|| true` at runtime while matching neither scan. Catch the
            # line-split coat too: a line ending in `||` (or `;`) whose next
            # line is exactly the swallow token, indented like any folded
            # continuation. Runs on the same excised block, so the
            # documented exemptions above extend to it unchanged; audited
            # zero-for-zero against every gate job's real steps before
            # being added.
            for pattern in (
                r"(?m)\|\|[ \t]*\n[ \t]+(?:true|:|exit 0)[ \t]*$",
                r"(?m);[ \t]*\n[ \t]+(?:true|:|exit 0)[ \t]*$",
            ):
                self.assertNotRegex(
                    block,
                    pattern,
                    f"{name} must not swallow a command's exit status with "
                    f"the line-split idiom /{pattern}/: a folded `run: >-` "
                    "block re-joins it at runtime, the leg would report "
                    "success on a real compile or test failure and "
                    "required-gate would accept it",
                )
            # A `set +e` scan was considered here and deliberately NOT
            # added: the three current sites (windows-rust-test's submodule
            # init timing probe and its two cargo-check timing steps) all
            # capture `$?` explicitly, restore `set -e` immediately, and
            # re-raise via `exit "$status"`, so a blanket ban would need
            # per-site exemptions that rot. Revisit only if a `set +e`
            # appears WITHOUT its paired restore-plus-explicit-status
            # handling.

    def test_commit_message_push_lane_skips_only_without_a_usable_boundary(self):
        # The push lane validates before..HEAD. A ref creation reports the
        # zero SHA and a force-push may report a head the fresh checkout no
        # longer has; with no usable boundary the validator's missing-base
        # fallback sweeps the whole lineage and false-reds on
        # pre-convention history. The job must skip explicitly in both
        # cases and never fall through to the validator without a real
        # boundary — in particular no rev-list root fallback: root..HEAD is
        # the whole lineage minus the root commit, byte-identical to the
        # old behavior. commit-message's job-level if is deliberately not
        # in GATE_JOB_LEVEL_IFS (its skip is caught by required-gate's base
        # check), so this pins the run block instead.
        body = _without_yaml_comments(
            self.pr_workflow.split(
                "\n  commit-message:", maxsplit=1
            )[1].split("\n  version-consistency:", maxsplit=1)[0]
        )
        zero_guard = body.index(
            'if [ "$before" = "0000000000000000000000000000000000000000" ]'
        )
        missing_guard = body.index('git cat-file -e "$before^{commit}"')
        skip = body.index("exit 0")
        validate = body.index('validate-commit-msg.py --range "$before"')
        self.assertLess(zero_guard, missing_guard)
        self.assertLess(missing_guard, skip)
        self.assertLess(skip, validate)
        self.assertNotIn("rev-list --max-parents=0", body)

    def test_gate_job_level_ifs_are_pinned_verbatim(self):
        # Round-52 review: a job-level `if: >-` folded block can get
        # `&& false` appended inside its `${{ }}` block (or after `}}` on
        # the single-line form). The leg then skips while required-gate's
        # success|skipped loop accepts it, and every routing pin above —
        # which asserts SUBSTRINGS of the condition — stays green. Pin the
        # exact full text of every gate job's job-level `if:` (extracted
        # line-normalized, so pure re-indentation still matches but any
        # content change does not): an appended `&& false`, a deleted
        # routing branch, or a flipped draft gate fails here.
        for job, expected in GATE_JOB_LEVEL_IFS.items():
            with self.subTest(job=job):
                actual = _extract_job_level_if(
                    _extract_job_block(self.pr_workflow, job)
                )
                self.assertEqual(
                    actual,
                    expected,
                    f"{job}'s job-level `if:` drifted from the pinned text; "
                    "an appended `&& false` (or a deleted routing branch) "
                    "silently skips the leg while required-gate accepts "
                    "'skipped'",
                )

    def test_pinned_gate_step_names_are_unique_within_their_job(self):
        # Round-52 review: the name+`if` step pins are assertIn — a decoy
        # duplicate step carrying the pinned name (and the pinned `if`)
        # satisfies them while the REAL step's `if` is flipped or its run
        # body disabled; the job reports success without executing the
        # pinned command (mutation-verified bypass on cli-test). Every
        # step name this suite pins inside a gate job must occur EXACTLY
        # ONCE in that job's block.
        for job, names in PINNED_GATE_STEP_NAMES.items():
            block = _without_yaml_comments(_extract_job_block(self.pr_workflow, job))
            for name in names:
                with self.subTest(job=job, step=name):
                    occurrences = [
                        line
                        for line in block.splitlines()
                        if line.strip() == f"- name: {name}"
                    ]
                    self.assertEqual(
                        len(occurrences),
                        1,
                        f"{job}: pinned step name '{name}' must occur exactly "
                        "once; a decoy duplicate satisfies the name+`if` "
                        "assertIn pins while the real step is disabled",
                    )

    def test_required_gate_membership_triples_pin_the_unpinned_legs(self):
        # Round-52 review: rust-test, frontend-test, relay-test, rust-lint
        # and macos-codex-runtime-test had NO membership pins — unlike
        # cli-test/cli-lint/knowledge-rust above. Unwiring one of them from
        # required-gate (dropping the needs entry, the env backfill or the
        # summary-loop entry) kept the whole suite green while the gate
        # silently stopped consuming that leg. Pin the same triple for
        # each: needs entry, `<JOB>_RESULT:` backfill, loop entry.
        for job, result_env in (
            ("rust-test", "RUST_RESULT"),
            ("frontend-test", "FRONTEND_RESULT"),
            ("relay-test", "RELAY_RESULT"),
            ("rust-lint", "RUST_LINT_RESULT"),
            ("macos-codex-runtime-test", "MACOS_CODEX_RESULT"),
            ("rust-loongarch64-check", "RUST_LOONGARCH64_CHECK_RESULT"),
        ):
            with self.subTest(job=job):
                self.assert_required_gate_wiring(job, result_env)

    def test_fast_gate_checkout_has_no_ref_indirection(self):
        # Round-52 review: fast-gate RUNS this suite (the runner line is
        # pinned above), so a `ref:` under its actions/checkout makes the
        # whole gate — and every pin in this file — validate another
        # commit (e.g. refs/heads/main) instead of the PR head, while
        # required-gate stays green. Pin the checkout step's exact text
        # (end-anchored by full equality, so an inserted `ref:` line or
        # any other `with:` drift fails) plus an explicit `ref:` ban.
        fast_gate = _extract_job_block(self.pr_workflow, "fast-gate")
        self.assertEqual(
            fast_gate.count("uses: actions/checkout"),
            1,
            "fast-gate must keep exactly one checkout step; a second one "
            "could shadow the pinned head checkout",
        )
        checkout = fast_gate.split(
            "- name: Checkout (含 submodule,fork 为 public 直接拉)",
            maxsplit=1,
        )[1].split("\n      - name:", maxsplit=1)[0].strip()
        self.assertEqual(
            checkout,
            "uses: actions/checkout@v7\n"
            "        with:\n"
            "          submodules: false\n"
            "          fetch-depth: 0",
            "fast-gate's checkout arguments drifted from the pinned block: "
            "a `ref:` here runs this whole gate suite against another "
            "commit instead of the PR head",
        )
        self.assertNotIn(
            "ref:",
            checkout,
            "fast-gate's checkout must not pin a `ref:` — the suite must "
            "validate the commit under test, not a mutable branch",
        )

    def test_run_heavy_rust_checks_value_is_pinned(self):
        # Round-52 review: the heavy-check switch was pinned by NAME
        # presence only (assertIn in
        # test_rust_modes_run_combined_full_regression_only_for_high_risk),
        # so rewriting the value to a draft-gated (or constant-false)
        # expression silently disabled the clippy/doc hard gates for
        # draft PRs while every consumer pin (`env.RUN_HEAVY_RUST_CHECKS
        # == 'true'`) stayed green. Pin the full value line, end-anchored
        # by its trailing newline so an appended tail fails too, and keep
        # the definition unique.
        self.assertEqual(
            len(
                re.findall(
                    r"^\s*RUN_HEAVY_RUST_CHECKS:",
                    self.pr_workflow,
                    flags=re.MULTILINE,
                )
            ),
            1,
            "RUN_HEAVY_RUST_CHECKS must be defined exactly once (rust-lint's "
            "job env); a second definition could shadow the pinned value",
        )
        rust_lint = _extract_job_block(self.pr_workflow, "rust-lint")
        self.assertIn(
            "      RUN_HEAVY_RUST_CHECKS: "
            "${{ github.event_name != 'pull_request' || "
            "github.event.pull_request.draft == false }}\n",
            rust_lint,
            "RUN_HEAVY_RUST_CHECKS's value drifted: a draft-gated or "
            "constant-false rewrite silently disables the clippy/doc hard "
            "gates while the step pins still name the switch",
        )

    def test_benchmark_jobs_stay_out_of_product_pr_workflow(self):
        self.assertNotIn("\n  benchmark-contract:", self.pr_workflow)
        self.assertNotIn("\n  benchmark-test:", self.pr_workflow)
        changes = _changes_block(self.pr_workflow)
        self.assertNotIn("benchmark:", changes)
        self.assertNotIn("benchmark_cli:", changes)
        self.assertNotIn("benchmark_headless:", changes)
        self.assertNotIn("benchmark_codewhale:", changes)

    def test_full_rust_filter_fails_closed_with_stable_module_boundaries(self):
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        rust_full = changes.split("            rust_full:", maxsplit=1)[1].split(
            "            knowledge_rust:", maxsplit=1
        )[0]
        rust_full_paths = _extract_quoted_paths(rust_full)
        self.assertIn(
            "predicate-quantifier: some-with-excludes",
            changes,
        )
        self.assertIn("pinvou3-app/src-tauri/**/*.rs", rust_full_paths)

        low_risk_boundaries = (
            "!pinvou3-app/src-tauri/src/features/feedback/**",
            "!pinvou3-app/src-tauri/src/features/personas/**",
            "!pinvou3-app/src-tauri/src/features/pet/**",
        )
        for boundary in low_risk_boundaries:
            self.assertIn(boundary, rust_full_paths)

        high_risk_examples = (
            "pinvou3-app/src-tauri/src/app/commands/chat.rs",
            "pinvou3-app/src-tauri/src/app/commands/interaction.rs",
            "pinvou3-app/src-tauri/src/app/commands/settings.rs",
            "pinvou3-app/src-tauri/src/features/knowledge/mod.rs",
            "pinvou3-app/src-tauri/src/features/review/mod.rs",
            "pinvou3-app/src-tauri/src/features/runtime_bundle/platform/mod.rs",
            "pinvou3-app/src-tauri/src/features/voice/voice_asr.rs",
            "pinvou3-app/src-tauri/src/features/updater/mod.rs",
            "pinvou3-app/src-tauri/src/features/future_feature/mod.rs",
            "pinvou3-app/src-tauri/src/features/assistant/product_runtime/headless_bridge_contract_tests.rs",
        )
        for path in high_risk_examples:
            self.assertTrue(
                _matches_paths_filter(path, rust_full_paths),
                f"unclassified/high-risk Rust path must run full tests: {path}",
            )

        low_risk_examples = (
            "pinvou3-app/src-tauri/src/features/feedback/mod.rs",
            "pinvou3-app/src-tauri/src/features/personas/mod.rs",
            "pinvou3-app/src-tauri/src/features/pet/platform/detach.rs",
        )
        for path in low_risk_examples:
            self.assertFalse(
                _matches_paths_filter(path, rust_full_paths),
                f"documented low-risk leaf should use the fast route: {path}",
            )

        self.assertNotIn(
            ".github/workflows/pr-check.yml",
            rust_full_paths,
            "workflow policy changes must not link the full application tests",
        )

        literal_feature_files = [
            path
            for path in rust_full_paths
            if "/src/features/" in path
            and path.endswith(".rs")
            and "*" not in path
        ]
        self.assertEqual(
            literal_feature_files,
            [],
            "rust_full must not enumerate internal feature files",
        )

    def test_rust_modes_run_combined_full_regression_only_for_high_risk(self):
        self.assertIn("merge_group:", self.pr_workflow)
        self.assertIn("ci:full-rust", self.pr_workflow)
        rust_lint = _extract_job_block(self.pr_workflow, "rust-lint")
        self.assertIn("timeout-minutes: 60", rust_lint)
        self.assertIn("RUN_HEAVY_RUST_CHECKS", rust_lint)
        self.assertIn("github.event.pull_request.draft == false", rust_lint)
        self.assertIn("needs.changes.outputs.rust_dependencies == 'true'", rust_lint)
        self.assertNotIn("headless_bridge_contract_tests", rust_lint)

        rust_test = _extract_job_block(self.pr_workflow, "rust-test")
        # rust-test's job-level routing (push, merge_group+rust_full, ready
        # non-draft PRs, rust_full/rust_code+ci:full-rust) is pinned verbatim
        # by GATE_JOB_LEVEL_IFS["rust-test"]; the asserts below keep the
        # step-level pins that `if:` cannot cover.
        self.assertIn(
            "cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml --lib "
            "--features benchmark-hooks --locked -- --test-threads=1",
            rust_test,
        )
        self.assertIn(
            "cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml --lib "
            "--features benchmark-hooks --locked --no-run",
            rust_test,
        )
        # push(main) 只编译暖 cache,不执行测试:MQ 已对同一组合树跑过全量测试;
        # push 恢复暖 cache 后跑全量测试曾连续触发 hosted runner 失联(见 workflow 注释)。
        # Round-53 review: these name+`if` pairs are END-ANCHORED like the
        # round-51 cli-test pins — each pinned string ends with the `if:`
        # line's trailing "\n", so a suffix mutation (`&& false`, a trailing
        # comment) fails the pin instead of silently skipping the leg's
        # tests while required-gate accepts 'skipped'.
        self.assertIn(
            "- name: cargo test --lib（含 strict_mode 回归；真 bge-m3/vLLM 测试已 #[ignore]）\n"
            "        if: ${{ github.event_name != 'push' }}\n",
            rust_test,
        )
        self.assertIn(
            "- name: cargo test --lib --no-run (push main 仅编译暖 cache)\n"
            "        if: ${{ github.event_name == 'push' }}\n",
            rust_test,
        )
        # 16GB runner 失联防护:编译与执行拆成独立 step(失联后日志全丢,按 step
        # 状态定位阶段),CI 关 DWARF 缩小测试二进制降低链接内存峰值。有效内存
        # 由 job 开头的 zram/swap 扩容 step(scripts/ci-memory-setup.sh)提供;
        # 看门狗已删除,不再抢先杀编译进程。
        self.assertIn(
            "- name: cargo test --lib --no-run（编译链接测试二进制）\n"
            "        if: ${{ github.event_name != 'push' }}\n",
            rust_test,
        )
        self.assertIn(
            'sudo --preserve-env=GITHUB_ACTIONS,PINVOU3_CI_DISABLE_ZRAM,'
            'RUNNER_ENVIRONMENT bash'
            ' "${{ github.workspace }}/scripts/ci-memory-setup.sh"',
            rust_test,
        )
        self.assertNotIn("ci-memguard", self.pr_workflow)
        self.assertIn('CARGO_PROFILE_DEV_DEBUG: "0"', rust_test)
        self.assertIn("timeout-minutes: 120", rust_test)
        self.assertIn(
            'RUSTFLAGS: "-C link-arg=-fuse-ld=lld '
            '-C link-arg=-Wl,--thinlto-jobs=1 '
            '-C link-arg=-Wl,--threads=1"',
            rust_test,
        )

    def test_all_linux_jobs_enlarge_runner_memory(self):
        # Every ubuntu-* job must run the zram/swap memory setup right after
        # checkout; Windows/macOS jobs are out of scope (hosted images there
        # have different memory characteristics).
        # Only split at 2-space-indented `key:` lines (job/trigger boundaries),
        # not at deeper indentation.
        setup_step = "- name: Set up zram and swap"
        blocks = re.split(
            r"\n  (?=[A-Za-z0-9_-]+:\s*$)", self.pr_workflow, flags=re.MULTILINE
        )
        linux_jobs = [
            block
            for block in blocks
            if re.search(r"^    runs-on: ubuntu", block, flags=re.MULTILINE)
        ]
        self.assertGreaterEqual(len(linux_jobs), 10)
        for job in linux_jobs:
            job_name = job.strip().split(":", maxsplit=1)[0]
            self.assertIn(
                setup_step,
                job,
                f"ubuntu job '{job_name}' must run scripts/ci-memory-setup.sh",
            )
            self.assertIn(
                '"${{ github.workspace }}/scripts/ci-memory-setup.sh"',
                job,
                f"ubuntu job '{job_name}' must invoke scripts/ci-memory-setup.sh"
                " via an absolute path (some jobs set a run working-directory)",
            )
            # An in-kernel hang cannot be interrupted by the userspace timeout
            # inside the script; the workflow-side `timeout 240` plus the
            # non-fatal wrapper is the only backstop (the last line of defense
            # the script header claims). A job missing the wrapper would burn
            # the whole job limit when it hangs, so the guard enforces an
            # identical structure at every call site.
            self.assertIn(
                "run: timeout --kill-after=15 240 sudo"
                " --preserve-env=GITHUB_ACTIONS,PINVOU3_CI_DISABLE_ZRAM,"
                "RUNNER_ENVIRONMENT bash"
                ' "${{ github.workspace }}/scripts/ci-memory-setup.sh"',
                job,
                f"ubuntu job '{job_name}' must hard-cap ci-memory-setup with"
                " 'timeout --kill-after=15 240' (userspace hang backstop) and"
                " pass GITHUB_ACTIONS, PINVOU3_CI_DISABLE_ZRAM and"
                " RUNNER_ENVIRONMENT through sudo",
            )
            self.assertIn(
                '|| echo "::warning::ci-memory-setup',
                job,
                f"ubuntu job '{job_name}' must keep ci-memory-setup non-fatal"
                " (degrade to stock runner memory with a ::warning)",
            )

    def test_d9_merged_shared_gates_are_load_bearing(self):
        # 2026-12-01 closed-side sync merge (D9 shard): the shared hardening
        # points merged into pr-check.yml must stay wired. Each assertion
        # pins one merged point: routing (script-only PRs must reach the legs
        # that execute them), test-thread stack shape, CLI apt build inputs,
        # the document-anchor gate, and the PR-time macOS scheduled spool
        # regression. Written against the open workflow's merged shape.
        changes = _changes_block(self.pr_workflow)
        # (1) scripts/ci-memory-setup.sh is executed by seven filter groups'
        # legs; a script-only edit must route to every leg that runs it
        # (r2 review minor: the round-1 fixwave legs were unpinned, so
        # deleting any routing entry stayed green). Judged on
        # extractor-extracted entries, not raw group text (round-8 review):
        # a 14-space comment spelling the literal must not keep a deleted
        # entry green.
        for group in ("rust_code", "rust_full", "cli_rust", "knowledge_rust",
                      "release_contract", "frontend", "relay"):
            self.assertIn(
                "scripts/ci-memory-setup.sh",
                _extract_quoted_paths(_dorny_filter_group(changes, group)),
                f"the {group} filter must route scripts/ci-memory-setup.sh",
            )
        # (2) the lockfile registry guard is executed by the rust-test leg, so
        # the script itself routes to rust_full; its behavior regression suite
        # is NOT routed — rust-test never executes that unittest module
        # (fast-gate's unconditional `unittest discover` does), and a route
        # would re-trigger this leg's full compile for no behavioral delta
        # (round-4 review). r2 review minor: also pin the guard step's
        # PRESENCE in the rust-test job — nothing else fails if the step is
        # deleted.
        rust_full_filter = _dorny_filter_group(changes, "rust_full")
        # Extracted entries, not raw text (round-8 review): a 14-space
        # comment spelling the literal must not keep a deleted entry green.
        self.assertIn(
            "scripts/test-registry-guard.py",
            _extract_quoted_paths(rust_full_filter),
        )
        # Round-6 review m-8: the suite file is fast-gate-only — keep it out
        # of EVERY route group, not just rust_full (a sneak into another leg
        # would re-run a full compile for no behavioral delta).
        route_groups = _dorny_filter_group_names(changes)
        for group in route_groups:
            self.assertNotIn(
                "scripts/tests/test_registry_guard.py",
                _dorny_filter_group(changes, group),
                f"the suite file is fast-gate-only; routing it into {group} "
                "re-runs that leg for nothing",
            )
        # (2b) scripts/ci-rust-disk.py is executed by the rust-test, cli-test,
        # and rust-loongarch64-check legs (round-7 review M-1: it was the one
        # executed script with NO changes-filter route, so a script-only PR
        # ran no leg that exercises the real sudo-env/disk-threshold wiring —
        # fast-gate's unittest covers logic, not wiring). Route it into
        # exactly the three groups whose legs run it: rust_full (rust-test +
        # the loongarch OR-arm), cli_rust (cli-test + the loongarch OR-arm),
        # knowledge_rust (the loongarch OR-arm only — the knowledge-rust job
        # itself never executes the script). Every other group's legs are
        # linux-windows-macos legs that never run it; a sneak re-runs a full
        # compile for no behavioral delta. Presence pins judge
        # extractor-extracted entries, not raw group text (round-8 review) —
        # a comment spelling the literal must not keep a deleted entry green.
        for group in ("rust_full", "cli_rust", "knowledge_rust"):
            self.assertIn(
                "scripts/ci-rust-disk.py",
                _extract_quoted_paths(_dorny_filter_group(changes, group)),
                f"the {group} filter must route scripts/ci-rust-disk.py",
            )
        for group in route_groups:
            if group in ("rust_full", "cli_rust", "knowledge_rust"):
                continue
            self.assertNotIn(
                "scripts/ci-rust-disk.py",
                _dorny_filter_group(changes, group),
                f"no {group} leg executes scripts/ci-rust-disk.py; routing it "
                "there re-runs that leg for nothing",
            )
        self.assertIn(
            "python3 scripts/test-registry-guard.py",
            _extract_job_block(self.pr_workflow, "rust-test"),
            "the rust-test job must keep running the registry guard step",
        )
        # (3) fast-gate runs the document-anchor gate against the wired
        # script (a stale doc anchor must fail the gate, not rot silently).
        fast_gate_block = _extract_job_block(self.pr_workflow, "fast-gate")
        anchors_step = _step_named(fast_gate_block, "文档锚点门禁")
        self.assertIn("python3 scripts/check-doc-anchors.py", anchors_step)
        self.assertTrue(
            (ROOT / "scripts" / "check-doc-anchors.py").is_file(),
            "the wired document-anchor gate script must exist",
        )
        # (4)/(5) RUST_MIN_STACK must stay scoped to compile-time rustc via
        # RUSTC_WRAPPER; a workflow/job/step-wide value leaks into every
        # libtest thread and child runtime process. Check the whole workflow
        # (not just three job blocks) for block/quoted/flow keys and shell
        # assignments, then pin the compensating wrapper and 16 MiB harness
        # so removing one side cannot silently drop stack support.
        self.assertEqual(
            _rust_min_stack_assignments(self.pr_workflow),
            [],
            "no active RUST_MIN_STACK assignment may appear anywhere in"
            " pr-check.yml (workflow/job/step env or run scripts)",
        )
        wrappers = {
            "rust-test": "pinvou3-app/src-tauri/scripts/rustc-stack-wrapper",
            "windows-rust-test": "pinvou3-app/src-tauri/scripts/rustc-stack-wrapper.exe",
            "macos-rust-check": "pinvou3-app/src-tauri/scripts/rustc-stack-wrapper",
        }
        self.assertTrue(
            (ROOT / "pinvou3-app" / "src-tauri" / "scripts" / "rustc-stack-wrapper").is_file(),
            "the rustc stack wrapper script must exist",
        )
        for job, wrapper in wrappers.items():
            job_block = _without_inline_comments(
                _extract_job_block(self.pr_workflow, job)
            )
            self.assertIn(
                "RUSTC_WRAPPER: ${{ github.workspace }}/" + wrapper,
                job_block,
                f"the {job} job must keep the compile-time-only RUSTC_WRAPPER",
            )
        test_support = (
            ROOT / "pinvou3-app" / "src-tauri" / "src" / "platform" / "test_support.rs"
        ).read_text(encoding="utf-8")
        self.assertIn("pub(crate) fn run_engine_test", test_support)
        self.assertIn(
            "stack_size(16 * 1024 * 1024)",
            test_support,
            "the shared real-engine test harness must keep its 16 MiB stack",
        )
        route_wire_tests = (
            ROOT
            / "pinvou3-app"
            / "src-tauri"
            / "src"
            / "features"
            / "assistant"
            / "route_wire_cap_tests.rs"
        ).read_text(encoding="utf-8")
        self.assertNotIn(
            "#[tokio::test",
            route_wire_tests,
            "real-engine route-wire tests must run on the 16 MiB harness, not"
            " on a libtest-current-thread runtime",
        )
        self.assertGreaterEqual(
            route_wire_tests.count("run_engine_test("),
            3,
            "all three real-engine route-wire tests must use the harness",
        )
        multiagent_tests = (
            ROOT
            / "pinvou3-app"
            / "src-tauri"
            / "src"
            / "features"
            / "assistant"
            / "multiagent_regression_tests.rs"
        ).read_text(encoding="utf-8")
        self.assertIn("run_engine_test(", multiagent_tests)
        marketplace_uninstall_tests = (
            ROOT
            / "pinvou3-app"
            / "src-tauri"
            / "src"
            / "features"
            / "assistant"
            / "engine_pool"
            / "marketplace_uninstall.rs"
        ).read_text(encoding="utf-8")
        self.assertGreaterEqual(
            marketplace_uninstall_tests.count("run_engine_test("),
            4,
            "all real-engine marketplace uninstall tests must use the harness",
        )
        for relative in (
            "pinvou3-app/src-tauri/src/features/assistant/forwarder_native_tests.rs",
            "pinvou3-app/src-tauri/src/app/commands/marketplace/uninstall_native_tests.rs",
        ):
            source = (ROOT / relative).read_text(encoding="utf-8")
            self.assertIn(
                "thread_stack_size(16 * 1024 * 1024)",
                source,
                f"{relative} must give its tokio workers the 16 MiB stack floor",
            )
            self.assertIn(
                "run_on_engine_thread(",
                source,
                f"{relative} must give its harness thread the 16 MiB stack floor",
            )
        # (6) the Linux CLI legs install libclang-dev (libspa-sys bindgen
        # build input) and tzdata (named-zone data for DST contracts), and
        # assert the zone file actually landed.
        for job in ("cli-test", "cli-lint"):
            job_block = _extract_job_block(self.pr_workflow, job)
            self.assertIn(
                "build-essential pkg-config cmake libclang-dev tzdata",
                job_block,
                f"the {job} apt list must carry libclang-dev and tzdata",
            )
            self.assertIn(
                "test -r /usr/share/zoneinfo/America/New_York",
                job_block,
                f"the {job} setup must assert named-zone data is present",
            )
            self.assertIn(
                "DEBIAN_FRONTEND=noninteractive",
                job_block,
                f"the {job} apt install must stay non-interactive",
            )
        # (7) a scheduled spool regression runs at PR time on macOS (the
        # surface previously only executed after merge), with a hard
        # exactly-once guard. The non-UTF-8 premise is Linux-only by
        # construction (APFS EILSEQ; #819) — the Linux rust-test leg and the
        # test-registry guard cover it — so the macOS step pins the closest
        # macOS-runnable sibling of the same starvation surface instead.
        macos_block = _extract_job_block(self.pr_workflow, "macos-rust-check")
        spool_step = _step_named(
            macos_block, "macOS scheduled spool entry-handling regression"
        )
        self.assertIn(
            "features::scheduled::tasks::creation_requests::tests::"
            "vanished_ghost_skipped_and_dangling_link_answered_terminally",
            spool_step,
        )
        self.assertIn("github.event_name == 'pull_request'", spool_step)
        self.assertIn("test result: ok. 1 passed; 0 failed;", spool_step)

    def test_memory_setup_wrapped_at_every_call_site(self):
        # The wrapper contract is repo-wide, not just pr-check.yml: every
        # invocation of ci-memory-setup.sh in any workflow file must carry
        # the `timeout --kill-after=15 240` cap, the sudo env pass-through
        # and the non-fatal ::warning degradation on the same run line.
        workflows = sorted(
            list((ROOT / ".github/workflows").glob("*.yml"))
            + list((ROOT / ".github/workflows").glob("*.yaml"))
        )
        self.assertTrue(workflows, "no workflow files found under .github/workflows")
        call_sites = 0
        for workflow in workflows:
            text = _without_yaml_comments(workflow.read_text(encoding="utf-8"))
            for line in text.splitlines():
                if "scripts/ci-memory-setup.sh" not in line:
                    continue
                # paths-filter routing entries (e.g. pr-check.yml's changes
                # job routes the script into the rust legs) list the path but
                # never invoke it; only `run:` lines are call sites.
                if line.lstrip().startswith("- '"):
                    continue
                call_sites += 1
                self.assertIn(
                    "timeout --kill-after=15 240",
                    line,
                    f"{workflow.name}: the ci-memory-setup.sh call must be"
                    " capped by 'timeout --kill-after=15 240' (an in-kernel"
                    " hang is uninterruptible; the outer cap is the last"
                    " backstop)",
                )
                # sudo's default env_reset strips GITHUB_ACTIONS (the hosted
                # images keep no env_keep for it), which silently disables
                # the script's ::warning annotations, and strips the
                # PINVOU3_CI_DISABLE_ZRAM opt-out when a workflow sets it
                # through `env:`. Every call site must pass both through.
                # Some call sites additionally pass RUNNER_ENVIRONMENT (the
                # shared script short-circuits on `RUNNER_ENVIRONMENT ==
                # self-hosted`, and sudo's env_reset would strip it too) —
                # that extension is accepted, but GITHUB_ACTIONS and
                # PINVOU3_CI_DISABLE_ZRAM must never be dropped from the
                # preserve-env list and the invocation must stay on the
                # workspace-absolute script path.
                self.assertIn(
                    "sudo --preserve-env=GITHUB_ACTIONS,PINVOU3_CI_DISABLE_ZRAM",
                    line,
                    f"{workflow.name}: the ci-memory-setup.sh call must pass"
                    " GITHUB_ACTIONS and PINVOU3_CI_DISABLE_ZRAM through sudo"
                    " (env_reset would strip them, silently disabling the"
                    " ::warning annotations and the zram opt-out)",
                )
                self.assertIn(
                    'bash "${{ github.workspace }}/scripts/ci-memory-setup.sh"',
                    line,
                    f"{workflow.name}: the ci-memory-setup.sh call must"
                    " invoke the shared script via an absolute workspace"
                    " path on the same run line",
                )
                self.assertIn(
                    '|| echo "::warning::ci-memory-setup',
                    line,
                    f"{workflow.name}: the ci-memory-setup.sh call must stay"
                    " non-fatal (degrade to stock runner memory with a"
                    " ::warning)",
                )
        self.assertGreaterEqual(
            call_sites, 20, "expected the memory-setup wrapper at 20+ call sites"
        )

    def test_memory_setup_script_pins_annotations_and_honest_degradation(self):
        # Until now only the workflow call structure was pinned; the script
        # content itself had no coverage, so a regression back to a
        # misleading "kept the previous swap" message or to annotating
        # every recoverable slow path would stay green. Pin three anchor
        # groups: zswap disabled behind zram (exactly one compress-in-RAM
        # layer), single-line ::warning annotations, and honest failure text.
        source = (ROOT / "scripts" / "ci-memory-setup.sh").read_text(encoding="utf-8")
        # With zram active, zswap must be disabled explicitly; stock Ubuntu
        # kernels enable it and it would compress every swapped page twice.
        self.assertIn("echo 0 >/sys/module/zswap/params/enabled", source)
        # Degradations become step annotations in Actions, and the payload
        # must fold newlines and CRs: workflow commands are single-line, and
        # the runner's .NET line reader also treats a lone CR as a line
        # terminator (which could forge a second workflow command).
        self.assertIn('echo "::warning::[memory-setup] ${*//[', source)
        self.assertIn("${*//[$'\\r\\n']/ }", source)
        # Slow paths that normally recover (first modprobe miss on hosted
        # images, the image swap pre-activation, the as-is swapon retry and
        # the last-resort image swapfile after all layers) stay log-only;
        # annotating them would leave a standing warning on every job and
        # dilute real ones. The function body is pinned verbatim: turning it
        # back into a ::warning:: annotation turns this red.
        self.assertIn(
            'warn_recoverable() { echo "[memory-setup] WARNING: $*" >&2; }',
            source,
        )
        for recoverable in (
            'warn_recoverable "modprobe zram failed${modprobe_err:+: ${modprobe_err}};',
            'warn_recoverable "no swap active; activating the image swapfile'
            ' before the slow module install"',
            'warn_recoverable "swapon ${cand} failed as is; trying chmod 600'
            ' + mkswap + swapon once"',
            'warn_recoverable "no active swap after all layers; trying the'
            ' image-provided swapfile"',
        ):
            with self.subTest(recoverable=recoverable):
                self.assertIn(recoverable, source)
        # A failed disk-swap rebuild must carry its diagnostics, and
        # removed_note may only be set inside the branch where rm actually
        # succeeded (an unconditional assignment makes the guard dead code).
        self.assertIn(
            "if rm -f /mnt/swapfile; then\n"
            '        removed_note=" (the previous /mnt/swapfile was removed)"\n'
            "      fi",
            source,
        )
        self.assertNotIn("keeping the existing swap configuration", source)

    def test_windows_rust_test_parallel_phases_preserve_routing_and_coverage(self):
        # The all-target check and the linked regressions run as two matrix
        # legs of one required job. Splitting the compile graphs must not
        # turn either leg into an optional check, add a cache writer, or drop
        # a step from its leg.
        windows_rust_test = _without_yaml_comments(
            _extract_job_block(self.pr_workflow, "windows-rust-test")
        )
        self.assertIn("name: windows-rust-test (${{ matrix.phase }})", windows_rust_test)
        self.assertIn("fail-fast: false", windows_rust_test)
        self.assertIn("max-parallel: 2", windows_rust_test)
        self.assertIn("phase: [all-targets-check, regression]", windows_rust_test)
        # Routing is job level, so it applies to both legs unchanged.
        job_if = windows_rust_test.split("\n    if: >-", 1)[1].split("\n    strategy:", 1)[0]
        self.assertNotIn("matrix.phase", job_if)

        steps = re.split(r"\n      - name: ", windows_rust_test)[1:]
        phase_of = {}
        for step in steps:
            name = step.split("\n", 1)[0].strip()
            # Round-46 review: end-anchored, so the exact silent-skip
            # mutation this map advertises against — appending `&& false`
            # AFTER the closing braces — no longer still extracts the phase
            # name and passes. (`}} && false` suffix = the step skips while
            # the map reports it routed.)
            match = re.search(
                r"\n        if: \$\{\{ matrix\.phase == '([a-z-]+)' \}\}[ \t]*(?:\n|$)",
                step,
            )
            phase_of[name] = match.group(1) if match else None
        expected = {
            "Windows Rust 全目标检查": "all-targets-check",
            "pinvou-cli Windows compile check": "all-targets-check",
            "pinvou-cli Windows compile check (adapter-gaia test-support)": "all-targets-check",
            "Windows Rust 单元测试链接检查": "regression",
            "Windows 测试 exe 嵌入 Common-Controls v6 清单": "regression",
            "Windows 测试二进制导入诊断": "regression",
            "CodeWhale Windows PowerShell regressions": "regression",
            "Windows 原子替换状态机回归": "regression",
            # Round-44 review: the step carries all the CLI workspace's
            # Windows-gated pins, so its routing condition is load-bearing —
            # an `if: false` (or an unmatchable condition) would silently
            # skip it while every text pin below stays green.
            "pinvou-cli Windows-gated unit tests": "regression",
            # Shared setup runs on both legs.
            "初始化公共底座 submodule": None,
            "Cargo cache": None,
            "Windows Rust cache baseline diagnostics": None,
        }
        for name, phase in expected.items():
            with self.subTest(step=name):
                self.assertIn(name, phase_of)
                self.assertEqual(phase_of[name], phase)
        # Round-45 review: `phase_of` is a dict keyed by step name, so a
        # second step with the same name would shadow the pinned one and
        # keep every assertion above green while the real step's routing
        # `if` is flipped (the silent-skip bypass). Each pinned name must
        # appear exactly once.
        step_names = [
            step.split("\n", 1)[0].strip()
            for step in re.split(r"\n      - name: ", windows_rust_test)[1:]
        ]
        duplicated = {
            name for name in step_names if step_names.count(name) > 1
        }
        self.assertEqual(
            duplicated,
            set(),
            "duplicate step names shadow the phase map; the routing pins "
            f"cannot hold: {sorted(duplicated)}",
        )
        self.assertIn("--all-targets --features dev-tools", windows_rust_test)
        self.assertIn("--lib --no-run --locked --features benchmark-hooks --message-format=json",
                      windows_rust_test,
                      "round-45 review: the regression link check must compile the "
                      "benchmark-hooks contract module, or the round-44 filter for "
                      "windows_attachment_runtime_stays_security_gated matches 0 tests")

        # Both legs restore one established namespace; only regression on
        # main may save, so there is no second writer or new key.
        self.assertEqual(windows_rust_test.count("shared-key:"), 1)
        self.assertIn("shared-key: windows-rust-test", windows_rust_test)
        self.assertIn(
            "save-if: ${{ matrix.phase == 'regression' && "
            "github.ref == 'refs/heads/main' }}",
            windows_rust_test,
        )
        self.assertIn("WINDOWS_RUST_CACHE", windows_rust_test)
        self.assertIn("WINDOWS_RUST_TIMING", windows_rust_test)
        self.assertNotIn("actions/setup-node", windows_rust_test)
        # The workspaces list must be EXACTLY the three compiled entries:
        # the app workspace, the CodeWhale regression target, and pinvou-cli
        # (check leg + filtered regression tests). Dropping an entry
        # cold-compiles that workspace on the slowest leg again; adding one
        # silently rotates the exact key and grows the quota on that leg.
        # The block
        # is extracted from the Cargo cache STEP and bounded by indentation
        # (entry lines are indented deeper than the sibling `with:` keys):
        # a first-occurrence "workspaces: |" split over the whole job could
        # be captured by a decoy echo, and an exact-indent `shared-key:`
        # end anchor breaks silently when the `with:` keys are reordered.
        cargo_cache_step = windows_rust_test.split(
            "- name: Cargo cache", maxsplit=1
        )[1].split("\n      - name:", maxsplit=1)[0]
        self.assertIn(
            "workspaces: |", cargo_cache_step,
            "workspaces marker missing from the Cargo cache step — the "
            "extraction below must fail, not widen",
        )
        workspaces_lines = cargo_cache_step.split(
            "workspaces: |", maxsplit=1
        )[1].splitlines()[1:]
        workspaces_block = []
        for line in workspaces_lines:
            if line.strip() and not line.startswith("            "):
                break
            workspaces_block.append(line)
        workspaces_text = "\n".join(workspaces_block)
        workspaces_entries = sorted(
            line.strip() for line in workspaces_block if line.strip()
        )
        self.assertEqual(
            workspaces_entries,
            ["CodeWhale", "pinvou-cli", "pinvou3-app/src-tauri"],
            "the windows-rust-test cache must cache EXACTLY the three "
            "compiled workspaces: a dropped entry cold-compiles its "
            "workspace on every run, an extra entry silently rotates the "
            "exact key and grows the quota on the slowest leg",
        )

    def test_windows_regression_loop_pins_the_round43_and_round44_app_filters(self):
        # Round-44 review: six app-side cfg(windows) tests ran on no leg —
        # three in the dependencies platform module, two in codex_acp's
        # platform module, and the headless-bridge attachment security gate
        # (whose cfg(not(windows)) sibling DOES run on Linux rust-test). The
        # round-43 additions to this loop were themselves never pinned by
        # the policy suite, so a filter deletion would have gone unpunished.
        # Pin the loop's round-43/44 additions and its zero-match guard;
        # deleting one must fail the suite instead of silently orphaning the
        # pins again.
        windows_rust_test = _without_yaml_comments(
            _extract_job_block(self.pr_workflow, "windows-rust-test")
        )
        for needle in [
            "'failed_probe_never_deletes_an_existing_store_windows' \\",
            "'features::voice_shortcut::platform::tests::' \\",
            "'app::commands::dependencies::platform::windows::tests::' \\",
            "'features::codex_acp::platform::windows::tests::' \\",
            # Round-47 review: the 22 cfg(windows)-only tests under
            # platform::os::windows (windows_path 18 + windows_system 4)
            # executed on NO leg — the orphan class rounds 42-44 claimed
            # eliminated. The module filter runs them here; deleting it
            # re-orphans them, so it is pinned like its siblings.
            "'platform::os::windows::' \\",
            "'windows_attachment_runtime_stays_security_gated'; do",
            # The loop's zero-match guard is load-bearing (a renamed test
            # must fail the step, not pass silently).
            "回归过滤器 '$filter' 匹配 0 个测试",
        ]:
            self.assertIn(needle, windows_rust_test)
        # Round-32 review: the loop gains the executed-count guard its
        # pinvou-cli sibling grew in round-27 — an ignored-only run
        # prints "ok. 0 passed; N ignored" and passed the zero-match
        # guard alone. Round-35 review: the sibling run_filtered guard
        # carries the IDENTICAL needle text, so a whole-job assertIn was
        # satisfied by EITHER copy — deleting either guard left the suite
        # green. Pin THIS loop's copy inside its own step slice, and hold
        # the job-wide occurrence count at exactly two (one per guard
        # copy), so each copy binds individually.
        loop_steps = [
            step
            for step in re.split(r"\n      - name: ", windows_rust_test)[1:]
            if "/tmp/windows_regression.log" in step
        ]
        self.assertEqual(
            len(loop_steps),
            1,
            "exactly one step owns the src-tauri regression loop whose "
            "executed-count guard this pin binds",
        )
        self.assertIn(
            "^test result: ok\\. [1-9][0-9]* passed",
            loop_steps[0],
            "the loop's executed-count guard keeps a filter whose every "
            "match is #[ignore]d from passing the leg silently; this "
            "step-sliced pin must fail when THIS copy is deleted or its "
            "regex weakened",
        )
        self.assertIn(
            "regression filter '$filter' passed 0 tests — an ignored-only "
            "run must not pass the guard",
            loop_steps[0],
            "the loop guard's failure wording is pinned inside THIS "
            "step's slice so the sibling run_filtered guard cannot "
            "satisfy it",
        )
        self.assertEqual(
            windows_rust_test.count("^test result: ok\\. [1-9][0-9]* passed"),
            2,
            "the job must carry EXACTLY two executed-count guard copies "
            "(the regression loop and the pinvou-cli run_filtered body); "
            "a deleted or newly duplicated copy must fail the suite",
        )
        self.assertEqual(
            windows_rust_test.count("an ignored-only run must not pass the guard"),
            2,
            "the executed-count failure wording must appear exactly once "
            "per guard copy; a deleted or duplicated echo must fail the "
            "suite",
        )

    def test_memory_setup_disk_swap_is_mandatory(self):
        # Disk swap is mandatory (2026-09-19): with the zram pool capped at
        # 70% of RAM, the 8G /mnt swapfile is the only unbounded overflow
        # layer. A leftover opt-in switch turns this red; the main flow must
        # call setup_disk_swap unconditionally (top level, no indentation)
        # and the 8G size is pinned. The 2026-10 degraded-mode branch (no
        # zram swap active) doubles the size to 16G — the sole overflow layer
        # behind the ~14.2GB rust-test link peaks. The 2026-11-02 port of
        # pinvou3 #2211 (original design) keeps zram a required layer —
        # dropping to disk-only swap risks OOM on those peaks — so the
        # modprobe miss triggers one capped apt install (30s update + 130s
        # install, both with DPkg::Lock::Timeout 60, no blind retry: two
        # full attempts cannot fit the 240s wrapper and the measured 43-110s
        # install only ever died to the old 90s cap) followed by an in-flow
        # repair_dpkg_state call that heals dpkg state any mid-flight kill
        # leaves behind. The repair contract is pinned here: clock-bounded
        # configure retries (40s budget, 60s per-attempt cap, early stop on
        # real failures), stderr passthrough, the updates-journal gate, the
        # TERM route and the exit-path backstop. These text pins are cheap
        # drift alarms; production behavior is backed end-to-end by
        # CiMemorySetupRepairBehaviorTests (an emptied function body or a
        # dropped trap call turns red there with concrete diffs).
        source = (ROOT / "scripts" / "ci-memory-setup.sh").read_text(encoding="utf-8")
        self.assertNotIn("PINVOU3_CI_ENABLE_DISK_SWAP", source)
        self.assertIn("DISK_SWAP_SIZE_KIB=$((8 * 1024 * 1024))", source)
        self.assertIn("DISK_SWAP_SIZE_KIB=$((16 * 1024 * 1024))", source)
        self.assertIn(
            "swapon --show=NAME --noheadings 2>/dev/null | grep -q '/dev/zram'",
            source,
        )
        # Capped single-attempt install: exactly one install call site, both
        # apt calls wait out a held dpkg lock instead of failing into a
        # half-configured state. (Upstream's rebased head asserts the
        # opposite — assertNotIn("apt-get install") — because pinvou3 main
        # removed the install in a separate change; this repo ports the
        # original #2211 design and deliberately diverges here.)
        self.assertEqual(source.count("run_to 130 apt-get install"), 1)
        self.assertIn("run_to 30 apt-get update -qq -o DPkg::Lock::Timeout=60", source)
        self.assertEqual(source.count("-o DPkg::Lock::Timeout=60"), 2)
        self.assertIn(
            'warn "apt-get install ${modules_pkg} failed; repairing dpkg state, then retrying modprobe"',
            source,
        )
        # Repair net: definition, EXIT trap, and the in-flow call directly
        # followed by the modprobe retry (the sequence upstream's review
        # pinned to stop the call being dropped while the definition stays).
        self.assertIn("repair_dpkg_state() {", source)
        self.assertIn("trap repair_dpkg_state EXIT", source)
        self.assertIn(
            '    repair_dpkg_state\n    if ! modprobe_err="$(run_to 60 modprobe zram 2>&1)"; then',
            source,
        )
        self.assertIn("run_to 60 dpkg --configure -a", source)
        self.assertIn("wait_deadline=$(( $(date +%s) + 40 ))", source)
        self.assertIn(
            "    if (( attempt_secs >= 2 )) || (( $(date +%s) >= wait_deadline )); then",
            source,
        )
        self.assertIn("    sleep 5\n  done", source)
        self.assertIn(
            'warn "dpkg --configure -a (attempt ${attempt}) failed after ${attempt_secs}s, retrying${configure_err:+: ${configure_err}}"',
            source,
        )
        self.assertIn('log "dpkg admin state repaired (configure attempt ${attempt})"', source)
        self.assertIn(
            'compgen -G "${PINVOU3_CI_DPKG_UPDATES_DIR:-/var/lib/dpkg/updates}/[0-9]*" >/dev/null',
            source,
        )
        self.assertIn(
            'warn "dpkg --configure -a did not succeed; later apt-get steps in this job may still fail until it is run manually${audit_out:+ (dpkg --audit still reports: ${audit_out})}"',
            source,
        )
        self.assertIn("trap 'exit 143' TERM", source)
        self.assertIn(
            'log "provisioning the mandatory /mnt disk swap"\nsetup_disk_swap',
            source,
        )

    def test_memory_setup_module_install_capped_and_repair_gated(self):
        # End-to-end guard for the #2211 port (original design; repo
        # decision 2026-11-02 keeps zram a required layer, so a missing
        # module triggers a capped apt install rather than an immediate
        # degrade). The module loader must attempt the install exactly once
        # through the capped path, must never run `dpkg --configure -a`
        # in-flow on a clean admin state (repair_dpkg_state's audit +
        # journal gate must stay a no-op there), and must give up on zram
        # loudly when the module still cannot be loaded. Host operations
        # stubbed; never change the test machine's swap, sysfs or dpkg
        # state (both spool redirects point into a throwaway directory).
        # The real repair_dpkg_state is included so the clean-state
        # assertion proves the gate executed (exactly one audit call, no
        # configure call) instead of passing vacuously on a missing
        # function; the unexpected-error check turns any other missing
        # helper ("command not found") into a failure.
        source = (ROOT / "scripts" / "ci-memory-setup.sh").read_text(encoding="utf-8")
        # Execute the real module loader, repair gate and main fallback
        # flow with host operations stubbed.
        loader = source.split("setup_zram() {", 1)[1].split("# Mandatory disk swap:", 1)[0]
        repair = source.split("repair_dpkg_state() {", 1)[1].split(
            "# Primary repair entry point", 1
        )[0]
        main = source[source.index("if [[ ${PINVOU3_CI_DISABLE_ZRAM:-0}"):]
        cases = ((1, "0", 0), (124, "0", 0), (1, "1", 0), (1, "0", 1))
        for status, disabled, swap_status in cases:
            with self.subTest(modprobe_status=status, disabled=disabled, swap_status=swap_status):
                scratch = tempfile.mkdtemp(prefix="memory-setup-install-")
                self.addCleanup(shutil.rmtree, scratch, ignore_errors=True)
                calls_log = os.path.join(scratch, "calls.log")
                updates_dir = os.path.join(scratch, "updates")
                os.mkdir(updates_dir)
                harness = r'''
set -uo pipefail
log() { echo "$*"; }
warn() { echo "$*" >&2; }
warn_recoverable() { warn "$@"; }
run_to() { shift; "$@"; }
modprobe() { echo "module unavailable" >&2; return "$MODULE_STATUS"; }
apt-get() { echo "apt-get $*" >> "$CALLS_LOG"; return 1; }
dpkg() {
  echo "dpkg $*" >> "$CALLS_LOG"
  exit 0
}
swapon() { return 0; }
any_swap_active() { return "$SWAP_STATUS"; }
setup_disk_swap() { echo "disk-swap-kib=$DISK_SWAP_SIZE_KIB"; }
setup_zswap_fallback() { echo "zswap-fallback"; }
activate_image_swap_fallback() { echo "image-swap-fallback"; }
zramctl() { :; }
df() { :; }
'''
                shell = (
                    harness
                    + f"\nMODULE_STATUS={status}\nPINVOU3_CI_DISABLE_ZRAM={disabled}\n"
                    + f"SWAP_STATUS={swap_status}\n"
                    + "repair_dpkg_state() {" + repair
                    + "setup_zram() {" + loader + main
                )
                env = dict(os.environ)
                env["CALLS_LOG"] = calls_log
                env["PINVOU3_CI_DPKG_UPDATES_DIR"] = updates_dir
                result = subprocess.run(
                    ["bash", "-c", shell], capture_output=True, text=True, timeout=10,
                    env=env, encoding="utf-8",
                )
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                # No helper may go missing silently: the previous version of
                # this harness omitted repair_dpkg_state, whose rc-127
                # "command not found" fell through errexit-less and turned
                # the zero-dpkg assertion into a false positive.
                self.assertNotIn("command not found", output, output)
                calls = (
                    Path(calls_log).read_text(encoding="utf-8").splitlines()
                    if os.path.exists(calls_log) else []
                )
                if disabled == "0":
                    self.assertIn("module unavailable", output)
                    self.assertIn("installing linux-modules-extra", output)
                    # Exactly one capped update + one capped install.
                    self.assertEqual(
                        sum(1 for c in calls if c.startswith("apt-get update")), 1, calls,
                    )
                    self.assertEqual(
                        sum(1 for c in calls if c.startswith("apt-get install")), 1, calls,
                    )
                    # Clean-state gate, with the gate's execution itself
                    # proven: the in-flow repair audit runs exactly once and
                    # stays a no-op (zero configure invocations).
                    self.assertEqual(
                        sum(1 for c in calls if c == "dpkg --audit"), 1, calls,
                    )
                    self.assertEqual(
                        [c for c in calls if c.startswith("dpkg --configure")], [], calls,
                    )
                    self.assertIn("giving up on zram", output)
                else:
                    self.assertNotIn("installing linux-modules-extra", output)
                    self.assertEqual(calls, [], calls)
                self.assertIn("disk-swap-kib=16777216", output)
                self.assertIn("zswap-fallback", output)
                if swap_status:
                    self.assertIn("image-swap-fallback", output)

    def test_memory_setup_inflow_repairs_interrupted_dpkg_state(self):
        # Dirty-state leg of the in-flow repair gate: when the audit (or
        # the redirected updates journal) reports an interrupted dpkg, the
        # in-flow call inside the module loader must run one configure
        # attempt through the capped path and keep the shell green. The
        # clean-state no-op arm lives in
        # test_memory_setup_module_install_capped_and_repair_gated; the
        # full clock-bounded retry contract is covered by the
        # CiMemorySetupRepairBehaviorTests class against the whole script.
        source = (ROOT / "scripts" / "ci-memory-setup.sh").read_text(encoding="utf-8")
        loader = source.split("setup_zram() {", 1)[1].split("# Mandatory disk swap:", 1)[0]
        repair = source.split("repair_dpkg_state() {", 1)[1].split(
            "# Primary repair entry point", 1
        )[0]
        main = source[source.index("if [[ ${PINVOU3_CI_DISABLE_ZRAM:-0}"):]
        scratch = tempfile.mkdtemp(prefix="memory-setup-inflow-repair-")
        self.addCleanup(shutil.rmtree, scratch, ignore_errors=True)
        calls_log = os.path.join(scratch, "calls.log")
        updates_dir = os.path.join(scratch, "updates")
        os.mkdir(updates_dir)
        # A leftover updates journal: audit alone would look clean, the
        # journal gate must still trigger the configure attempt.
        with open(os.path.join(updates_dir, "0001leftover"), "w", encoding="utf-8") as f:
            f.write("replaying\n")
        harness = r'''
set -uo pipefail
log() { echo "$*"; }
warn() { echo "$*" >&2; }
warn_recoverable() { warn "$@"; }
run_to() { shift; "$@"; }
modprobe() { echo "module unavailable" >&2; return 1; }
apt-get() { echo "apt-get $*" >> "$CALLS_LOG"; return 1; }
dpkg() {
  echo "dpkg $*" >> "$CALLS_LOG"
  exit 0
}
swapon() { return 0; }
any_swap_active() { return 1; }
setup_disk_swap() { echo "disk-swap-kib=$DISK_SWAP_SIZE_KIB"; }
setup_zswap_fallback() { echo "zswap-fallback"; }
activate_image_swap_fallback() { echo "image-swap-fallback"; }
zramctl() { :; }
df() { :; }
'''
        shell = (
            harness
            + "\nPINVOU3_CI_DISABLE_ZRAM=0\n"
            + "repair_dpkg_state() {" + repair
            + "setup_zram() {" + loader + main
        )
        env = dict(os.environ)
        env["CALLS_LOG"] = calls_log
        env["PINVOU3_CI_DPKG_UPDATES_DIR"] = updates_dir
        result = subprocess.run(
            ["bash", "-c", shell], capture_output=True, text=True, timeout=10,
            env=env, encoding="utf-8",
        )
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertNotIn("command not found", output, output)
        calls = Path(calls_log).read_text(encoding="utf-8").splitlines()
        self.assertEqual(sum(1 for c in calls if c == "dpkg --audit"), 1, calls)
        self.assertEqual(sum(1 for c in calls if c.startswith("dpkg --configure")), 1, calls)
        self.assertIn("dpkg was left in an interrupted state", output)
        self.assertIn("dpkg admin state repaired (configure attempt 1)", output)

    def test_fetch_connectors_verifies_checksums_with_loud_diagnostics(self):
        # verify_file is called bare under `set -e` from three places (the
        # --check gate, the post-download recheck and the pre-install binary
        # check); a silent mismatch leaves the gate with nothing but
        # "exit code 1". The diagnostic lives inside verify_file so no call
        # site can drop it; the pre-download probe silences it explicitly.
        source = (ROOT / "scripts" / "fetch-connectors.sh").read_text(encoding="utf-8")
        self.assertIn(
            'echo "sha256 mismatch: $1 (expected $2, actual $(compute_sha256 "$1"))" >&2',
            source,
        )
        self.assertIn('echo "sha256 check failed: $1 is missing (expected $2)" >&2', source)
        self.assertIn(
            'echo "sha256 check failed: $1 is not readable (expected $2)" >&2', source
        )
        self.assertIn('[[ "$(compute_sha256 "$1")" == "$2" ]]', source)
        self.assertIn("return 1", source)
        # Three bare checks plus the silenced pre-download probe: the number
        # of verification points must not shrink quietly.
        self.assertEqual(
            source.count("verify_file "),
            4,
            "fetch-connectors.sh must keep verifying: --check gate,"
            " pre-download probe, post-download recheck and pre-install"
            " binary check",
        )
        self.assertIn('verify_file "$archive" "$expected" >/dev/null 2>&1', source)

    def test_windows_rust_test_cumulative_main_push_is_path_independent(self):
        # Main's Windows regression must remain independent of adjacent diff paths.
        windows_rust_test = _extract_job_block(
            self.pr_workflow, "windows-rust-test"
        )
        # The job-level routing (unconditional push, rust_full/cli_rust PR
        # legs, draft gate, label fallback, and the absence of merge_group)
        # is pinned verbatim by GATE_JOB_LEVEL_IFS["windows-rust-test"]; the
        # asserts below keep the non-if pins.
        # Cold Windows compile plus the lib link check recently died at the
        # 90-minute cap while passing runs already took 85-87 minutes; the
        # 2026-10-01 stable rollover to 1.99.0 invalidated the rust-cache key
        # so PR legs recompiled both workspaces cold and the link step alone
        # consumed 180 minutes (run 36919362322).
        # Job-level line anchor, same discipline as the macos fold pin:
        # a bare substring is satisfied by timeout-minutes: 2400 or by a
        # step-level 240 while the job cap reverts.
        self.assertIn("\n    timeout-minutes: 240\n", windows_rust_test)

        windows_rust_test = _without_yaml_comments(
            _extract_job_block(self.pr_workflow, "windows-rust-test")
        )
        self.assertIn(
            "defaults:\n      run:\n        shell: bash",
            windows_rust_test,
        )
        self.assertIn(
            "- name: Windows 原子替换状态机回归\n"
            "        if: ${{ matrix.phase == 'regression' }}\n"
            "        shell: bash\n"
            "        run: |",
            windows_rust_test,
        )
        self.assertIn(
            "- name: Windows 测试 exe 嵌入 Common-Controls v6 清单\n"
            "        if: ${{ matrix.phase == 'regression' }}\n"
            "        shell: pwsh\n"
            "        run: |",
            windows_rust_test,
        )
        self.assertIn(
            '"-outputresource:$($testExe.FullName);#1"',
            windows_rust_test,
        )
        self.assertIn(
            '"PINVOU3_TEST_EXE=$testExe" | Out-File',
            windows_rust_test,
        )
        self.assertIn(
            'test_exe="$(cygpath -u "$PINVOU3_TEST_EXE")"',
            windows_rust_test,
        )
        regression = windows_rust_test.split(
            "- name: Windows 原子替换状态机回归", maxsplit=1
        )[1]
        self.assertIn('"$test_exe" "$filter" --test-threads=1', regression)
        self.assertNotIn("cargo test", regression)
        self.assertIn(
            "'connector_introspection_guard_matches_complete_names_only'",
            regression,
            "Windows must execute the PowerShell connector-introspection hook regression",
        )

        self.assert_required_gate_wiring("windows-rust-test", "WINDOWS_RUST_RESULT")

    def test_macos_rust_check_is_wired_into_required_gate(self):
        # Review finding: the new native macOS leg must satisfy the same
        # three-wiring rule as windows-rust-test (needs entry, env backfill,
        # summary-loop entry) -- otherwise removing the job keeps CI green
        # while the gate silently degrades.
        job_body = self.pr_workflow.split("\n  macos-rust-check:", maxsplit=1)[1]
        job = re.split(r"\n  [a-zA-Z]", job_body, maxsplit=1)[0]
        self.assertIn("needs: changes", job)
        self.assertIn("MACOS_RUST_CHECK_RESULT", self.pr_workflow)
        required_gate = self._required_gate()
        self.assertIn("- macos-rust-check", required_gate)
        self.assertIn("MACOS_RUST_CHECK_RESULT", required_gate)
        self.assertIn('"macos-rust-check:$MACOS_RUST_CHECK_RESULT"', required_gate)

    def test_windows_browser_wrapper_lifecycle_runs_in_required_native_job(self):
        changes = _changes_block(self.pr_workflow)
        # Extracted entries of the windows_codex group only:
        # a raw suffix split spans every later filter group, so an entry moved
        # into bundle_chain (or spelled only in a comment) used to satisfy
        # these pins without routing anything to the Windows lane.
        windows_codex_filter = _extract_quoted_paths(
            _dorny_filter_group(changes, "windows_codex")
        )
        self.assertIn(
            "pinvou3-app/src-tauri/resources/common/bundle/mcp-servers/browser-*",
            windows_codex_filter,
        )
        self.assertIn(
            "pinvou3-app/tests/browser_wrapper_windows_lifecycle.test.mjs",
            windows_codex_filter,
        )
        self.assertIn(
            "pinvou3-app/tests/browser_wrapper_lazy.test.mjs",
            windows_codex_filter,
        )

        windows_job = re.split(
            r"\n  [a-zA-Z0-9_-]+:",
            self.pr_workflow.split("\n  windows-codex-runtime-test:", maxsplit=1)[1],
            maxsplit=1,
        )[0]
        self.assertIn("needs.changes.outputs.windows_codex == 'true'", windows_job)
        self.assertIn("runs-on: windows-latest", windows_job)
        self.assertIn("Windows browser wrapper lifecycle regression", windows_job)
        self.assertIn(
            "node --test pinvou3-app/tests/browser_wrapper_windows_lifecycle.test.mjs",
            windows_job,
        )
        self.assertIn(
            "node pinvou3-app/tests/browser_wrapper_lazy.test.mjs",
            windows_job,
        )
        self.assertIn('PINVOU3_TEST_BROWSER_NO_HOST: "1"', windows_job)

        required_gate = self._required_gate()
        self.assertIn("- windows-codex-runtime-test", required_gate)
        self.assertIn("WINDOWS_CODEX_RESULT", required_gate)

    def test_windows_executed_test_helpers_route_to_windows_codex_job(self):
        self._assert_windows_executed_helper_routes(self.pr_workflow)

    def _assert_windows_executed_helper_routes(self, workflow_text):
        # Review #941 item 4: helper-only PRs matched only `frontend` (whose
        # Ubuntu lane skips these win32 legs), skipped windows-codex-runtime-test
        # via its job `if:`, and still passed required-gate.
        helpers = (
            "pinvou3-app/tests/helpers/claude-acp-startup-probe.cjs",
            "pinvou3-app/tests/helpers/browser-wrapper-host-fixture.mjs",
            "pinvou3-app/tests/helpers/browser-wrapper-fixture-cleanup.mjs",
            "pinvou3-app/tests/helpers/browser-wrapper-held-result.mjs",
            "pinvou3-app/tests/helpers/fixture-scope.mjs",
            "pinvou3-app/tests/helpers/http-fixture.mjs",
            "pinvou3-app/tests/helpers/owned-server.mjs",
            "pinvou3-app/tests/helpers/ndjson-child-driver.mjs",
        )
        changes = _changes_block(workflow_text)
        windows_codex_filter = _extract_quoted_paths(
            _dorny_filter_group(changes, "windows_codex")
        )
        for helper in helpers:
            with self.subTest(helper=helper):
                self.assertIn(helper, windows_codex_filter)
                self.assertTrue(
                    _matches_paths_filter(helper, windows_codex_filter),
                    f"{helper} does not match windows_codex filter globs",
                )

        windows_job = _without_inline_comments(
            _extract_job_block(workflow_text, "windows-codex-runtime-test")
        )
        self.assertIn("needs: changes", windows_job)
        job_if = re.search(r"(?m)^    if: (.+)$", windows_job)
        self.assertIsNotNone(job_if, "windows-codex-runtime-test missing job if:")
        self.assertIn(
            "needs.changes.outputs.windows_codex == 'true'",
            job_if.group(1),
        )

    def test_windows_python_dependency_contract_runs_in_required_native_job(self):
        changes = _changes_block(self.pr_workflow)
        # Anchor on the 12-space-indented dorny filter key (not the 8-space outputs
        # mapping) and capture only the entry lines of that one filter group, so
        # moving the ps1 route into another filter fails this assertion.
        # Extracted entries, not raw text: a comment spelling
        # the literal must not keep a deleted entry green.
        windows_codex_filter = _extract_quoted_paths(
            _dorny_filter_group(changes, "windows_codex")
        )
        self.assertIn(
            "pinvou3-app/tests/windows_python_dependency_contract.ps1",
            windows_codex_filter,
        )
        # The VC++ temp-preflight pins inside windows_runtime_packaging_contract.test.js
        # target src-tauri/packaging/windows/nsis/vcredist-temp-preflight.ps1, so edits
        # to that file must trigger the only job that runs the pins.
        self.assertIn(
            "pinvou3-app/src-tauri/packaging/windows/nsis/**",
            windows_codex_filter,
        )
        # The behavior witnesses run in windows-codex-runtime-test, so their
        # route entries must live in the windows_codex filter group.
        for trigger in (
            "pinvou3-app/tests/windows_runtime_transport_behavior.ps1",
            "pinvou3-app/tests/windows_nsis_staging_behavior.ps1",
        ):
            self.assertIn(trigger, windows_codex_filter)
        self.assertIn(
            "pinvou3-app/tests/windows_runtime_release_behavior.ps1",
            windows_codex_filter,
        )
        self.assertNotIn(
            "pinvou3-app/tests/windows_runtime_installer_integration.test.js",
            windows_codex_filter,
        )

        windows_job = re.split(
            r"\n  [a-zA-Z0-9_-]+:",
            self.pr_workflow.split("\n  windows-codex-runtime-test:", maxsplit=1)[1],
            maxsplit=1,
        )[0]
        # Exact step name, not a prefix: the job also runs
        # test:windows-runtime-manifest and test:windows-runtime-cache, and a
        # prefix match would stay green after the packaging-contract step
        # itself is deleted.
        self.assertIn(
            "npm --prefix pinvou3-app run test:windows-runtime\n",
            windows_job,
        )
        self.assertIn(
            "npm --prefix pinvou3-app run test:nsis-resource-staging\n",
            windows_job,
        )

        required_gate = self._required_gate()
        self.assertIn("- windows-codex-runtime-test", required_gate)

    def test_windows_rustup_repair_runs_in_required_native_job(self):
        changes = _changes_block(self.pr_workflow)
        self.assertIn(
            "windows_rustup_repair: ${{ steps.filter.outputs.windows_rustup_repair }}",
            changes,
        )
        # Extracted entries, not raw text (round-8 review): a comment spelling
        # a trigger literal must not keep a deleted entry green.
        repair_filter = _extract_quoted_paths(
            _dorny_filter_group(changes, "windows_rustup_repair")
        )
        for trigger in (
            ".github/workflows/pr-check.yml",
            "pinvou3-app/scripts/ci/**",
            "pinvou3-app/scripts/tauri/build.js",
            "pinvou3-app/tests/windows_rustup_repair_smoke.ps1",
            "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
            "pinvou3-app/src-tauri/rust-toolchain.toml",
            "pinvou3-app/package.json",
        ):
            self.assertIn(trigger, repair_filter)

        job_body = self.pr_workflow.split(
            "\n  windows-rustup-repair-test:", maxsplit=1
        )[1]
        job = re.split(r"\n  [a-zA-Z]", job_body, maxsplit=1)[0]
        self.assertIn("needs: changes", job)
        self.assertIn("needs.changes.outputs.windows_rustup_repair == 'true'", job)
        self.assertIn("runs-on: windows-latest", job)
        self.assertIn("npm --prefix pinvou3-app run test:windows-rustup-repair", job)
        # scripts/ci/** is in no node-test filter, so this job is the only
        # gate that pins ensure-rust-toolchain.ps1 through the node contract
        # test. Dropping the step would silently unpin the repair engine.
        self.assertIn(
            "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
            job,
        )
        # The contract test must run before the smoke: it fails in seconds on
        # engine drift, while the smoke pays a real toolchain download first.
        self.assertLess(
            job.index(
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js"
            ),
            job.index("npm --prefix pinvou3-app run test:windows-rustup-repair"),
        )

        # Same three-wiring rule as the other native legs: needs entry, env
        # backfill, and summary-loop entry.
        self.assert_required_gate_wiring(
            "windows-rustup-repair-test", "WINDOWS_RUSTUP_REPAIR_RESULT"
        )

    def test_release_contract_runs_for_ready_pr_queue_and_main(self):
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        release_contract_paths = changes.split(
            "            release_contract:", maxsplit=1
        )[1].split("            pet:", maxsplit=1)[0]
        self.assertIn(
            "- 'pinvou3-app/src-tauri/resources/**'",
            release_contract_paths,
        )
        self.assertIn(
            "- 'pinvou3-app/tests/knowledge_host_packaging.test.mjs'",
            release_contract_paths,
        )
        # The section boundary above must stay load-bearing: if the split
        # anchor stops matching (e.g. a filter rename), the slice silently
        # grows to the end of the changes block and these assertions
        # degrade into no-ops. This bit us once with a stale "l1:" anchor.
        self.assertNotIn(
            "- 'pinvou3-app/src/app/pet-main.jsx'",
            release_contract_paths,
        )

        release_contract = _without_yaml_comments(
            _extract_job_block(self.pr_workflow, "release-contract-test")
        )
        self.assertIn(
            "needs.changes.outputs.release_contract == 'true'",
            release_contract,
        )
        self.assertNotIn("github.event_name != 'merge_group'", release_contract)
        self.assertIn("github.event.pull_request.draft == false", release_contract)
        self.assertIn(
            "npm --prefix pinvou3-app run test:knowledge-host-packaging",
            release_contract,
        )

    def test_main_cache_writer_is_not_cancelled(self):
        concurrency = self.pr_workflow.split(
            "\nconcurrency:", maxsplit=1
        )[1].split("\njobs:", maxsplit=1)[0]
        self.assertIn(
            "cancel-in-progress: ${{ github.event_name == 'pull_request' }}",
            concurrency,
        )

    def test_all_required_workflows_report_on_merge_group(self):
        for workflow_path in REQUIRED_WORKFLOWS:
            workflow = workflow_path.read_text(encoding="utf-8")
            trigger = workflow.split("\non:", maxsplit=1)[1].split(
                "\npermissions:", maxsplit=1
            )[0]
            self.assertIn(
                "merge_group:",
                trigger,
                f"{workflow_path.name} 缺少 Merge Queue 触发",
            )

        dependency_review = (
            ROOT / ".github/workflows/dependency-review.yml"
        ).read_text(encoding="utf-8")
        secret_scan = (
            ROOT / ".github/workflows/secret-scan.yml"
        ).read_text(encoding="utf-8")
        dco = (ROOT / ".github/workflows/dco.yml").read_text(encoding="utf-8")
        self.assertIn("依赖审查已在各 PR 入队前验证", dependency_review)
        self.assertIn("密钥扫描已在各 PR 入队前验证", secret_scan)
        self.assertIn("DCO 已在各 PR 入队前验证", dco)
        self.assertNotIn("完整门禁已在 PR 入队前验证", self.pr_workflow)
        self.assertNotIn("github.event.merge_group.base_sha", dependency_review)
        self.assertNotIn("github.event.merge_group.head_sha", dependency_review)

    def test_merge_group_noop_workflows_skip_checkout_and_memory_setup(self):
        # dco.yml and dependency-review.yml report on merge_group through a
        # no-op echo step; real work runs only on pull_request. Checkout
        # exists only so ci-memory-setup can run, so both must be gated off
        # on merge_group (secret-scan parity) instead of doing a full
        # checkout + root memory setup on every queue entry.
        cases = (
            (
                "dco.yml",
                "signoff",
                "确认队列中的 PR 已通过 DCO",
                "Verify DCO sign-offs",
            ),
            (
                "dependency-review.yml",
                "dependency-review",
                "确认队列中的 PR 已通过依赖审查",
                "Review dependency changes",
            ),
        )
        for filename, job_name, queue_step_name, pr_step_name in cases:
            workflow = (
                ROOT / ".github" / "workflows" / filename
            ).read_text(encoding="utf-8")
            job = _extract_job_block(workflow, job_name)
            self.assertRegex(
                job,
                r"(?m)- uses: actions/checkout@v7\n"
                r"\s+if:\s*(?:\$\{\{\s*)?"
                r"github\.event_name != 'merge_group'"
                r"(?:\s*\}\})?\s*$",
                f"{filename}: checkout must be skipped on merge_group",
            )
            for step_name, condition in (
                ("Set up zram and swap", "github.event_name != 'merge_group'"),
                (queue_step_name, "github.event_name == 'merge_group'"),
                (pr_step_name, "github.event_name == 'pull_request'"),
            ):
                step = _step_named(job, step_name)
                self.assertRegex(
                    step,
                    r"(?m)^\s+if:\s*(?:\$\{\{\s*)?"
                    + re.escape(condition)
                    + r"(?:\s*\}\})?\s*$",
                    f"{filename}: {step_name!r} must carry {condition}",
                )

    def test_secret_scan_guard_and_cutoff_are_load_bearing(self):
        # The empty-scan guard must demand positive evidence of a non-zero
        # commit count: it is an inverted grep, so an empty log (gitleaks logs
        # to stderr, so a dropped 2>&1 empties the tee'd file), a "0 commits
        # scanned" no-op, or any other missing or renamed summary fails the
        # step instead of going green. The scan range must share the same
        # LEGACY_HISTORY_CUTOFF as the commit-message gate; drifting either
        # side alone would shift the trust boundary between secret scanning
        # and the commit convention. The range also carries
        # --diff-merges=first-parent: `git log -p` never shows merge patches,
        # so content introduced only in a merge result (evil merge, manual
        # merge bypassing the queue) would otherwise be invisible to this
        # scan; first-parent diffs also cover the queue's combination
        # commits. Dropping the flag would silently reopen that blind spot,
        # so it is pinned as part of the load-bearing shape.
        secret_scan = (
            ROOT / ".github/workflows/secret-scan.yml"
        ).read_text(encoding="utf-8")
        self.assertIn(
            "HEAD --diff-merges=first-parent\" 2>&1",
            secret_scan,
            "secret-scan.yml must scan merge-introduced content"
            " (--diff-merges=first-parent keeps evil/manual merges and"
            " queue combination commits inside the scan range)",
        )
        guard = re.search(
            r'if ! grep -Eq "([^"]+)" /tmp/gitleaks\.log', secret_scan
        )
        self.assertIsNotNone(
            guard, "secret-scan.yml must fail closed on missing scan evidence"
        )
        count_pattern = guard.group(1)
        # The gitleaks summary line is "N commits scanned." (ANSI-wrapped);
        # the guard pattern must accept that shape for N > 0 and reject both
        # the zero-commit summary and an empty log (no match at all).
        self.assertTrue(
            re.search(count_pattern, "395 commits scanned."),
            "guard pattern must accept a real non-zero gitleaks summary line",
        )
        self.assertFalse(
            re.search(count_pattern, "0 commits scanned."),
            "guard pattern must reject a zero-commit scan summary",
        )
        self.assertFalse(
            re.search(count_pattern, ""),
            "guard pattern must reject an empty scan log",
        )
        validator = (ROOT / "scripts/validate-commit-msg.py").read_text(
            encoding="utf-8"
        )
        match = re.search(r'LEGACY_HISTORY_CUTOFF = "([0-9a-f]{40})"', validator)
        self.assertIsNotNone(
            match, "validate-commit-msg.py is missing the LEGACY_HISTORY_CUTOFF constant"
        )
        self.assertIn(match.group(1), secret_scan)

    def test_mac_bundle_smoke_is_gated_on_bundle_chain_paths(self):
        # mac-build.yml's bundle_chain filter (before its 2026-10 fold into
        # pr-check's macos-rust-check) decided when to append the universal
        # bundle smoke. After the fold the filter moved into pr-check's
        # changes job, and the smoke step runs only on push with a
        # bundle_chain hit; this test pins: the filter entries are complete
        # (one missing = packaging-chain changes silently skip the smoke),
        # the smoke step consumes that output, and the PR/Queue side does not
        # run it (the PR side gets the lightweight contract from
        # release-contract-test, and a VERSION bump gets full dmg builds from
        # release-packages). VERSION is deliberately absent from the filter:
        # a real version-sync commit always touches
        # tauri.conf.json/package.json, entering bundle_chain through them.
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        self.assertIn("bundle_chain:", changes)
        bundle_chain_paths = _extract_quoted_paths(
            changes.split("            bundle_chain:", maxsplit=1)[1]
        )
        self.assertTrue(bundle_chain_paths, "bundle_chain parsed to an empty path list")
        for entry in (
            "pinvou3-app/scripts/tauri/**",
            "pinvou3-app/src-tauri/tauri.conf.json",
            "pinvou3-app/src-tauri/config/**",
            "pinvou3-app/src-tauri/packaging/**",
            "pinvou3-app/src-tauri/resources/**",
            "pinvou3-app/package.json",
            "pinvou3-app/package-lock.json",
            "pinvou3-app/vite.config.mjs",
        ):
            self.assertIn(
                entry,
                bundle_chain_paths,
                f"bundle_chain is missing the packaging-chain entry; this path "
                f"changing would silently skip the bundle smoke: {entry}",
            )

        macos_job = _extract_job_block(self.pr_workflow, "macos-rust-check")
        smoke_step = _without_yaml_comments(
            macos_job.split(
                "- name: Tauri bundle smoke", maxsplit=1
            )[1].split("\n      - name:", maxsplit=1)[0]
        )
        self.assertIn(
            "github.event_name == 'push' && needs.changes.outputs.bundle_chain == 'true'",
            smoke_step,
            "the bundle smoke must run only on push and only for packaging-chain changes",
        )
        self.assertIn(
            "node scripts/tauri/build.js build --target universal-apple-darwin",
            smoke_step,
        )
        self.assertNotIn(
            "continue-on-error",
            smoke_step,
            "the universal bundle smoke must be able to fail main "
            "(a broken macos packaging chain must be red)",
        )

    def test_macos_rust_check_routes_by_rust_filters_not_frontend_paths(self):
        # PR/MQ-side routing is pinned verbatim by
        # GATE_JOB_LEVEL_IFS["macos-rust-check"]: the job's `if:` must not
        # consume the frontend/pet outputs (it is a rust gate; frontend
        # changes are validated by frontend-test), main push stays
        # unconditional (the cumulative main-push contract, frontend-only
        # pushes included), and the PR branch keeps the rust_full/cli_rust
        # routing. This test keeps what the job-level `if:` cannot cover:
        # the bundle_chain filter must not treat pure-frontend src/** as a
        # packaging-chain change — but package.json/package-lock.json must
        # stay bundle_chain triggers (the lockfile affects the build).
        # Formerly pinned the standalone mac-build.yml trigger; the workflow
        # was folded into pr-check's macos-rust-check in 2026-10.
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        bundle_tail = changes.split("            bundle_chain:", maxsplit=1)[1]
        # bundle_chain is the last filter group and the extraction below has
        # no lower bound: a group appended after it would leak into the
        # extracted paths (the exact-entry pins would keep passing until a
        # negation false-fails). Pin the boundary instead.
        leaked_groups = [
            line
            for line in bundle_tail.splitlines()[1:]
            if re.fullmatch(r"            [A-Za-z0-9_-]+:", line)
        ]
        self.assertEqual(
            [], leaked_groups,
            "a new filter group after bundle_chain must re-bound this extraction",
        )
        bundle_chain_paths = _extract_quoted_paths(bundle_tail)
        self.assertNotIn(
            "pinvou3-app/src/**",
            bundle_chain_paths,
            "pure-frontend src/** must not enter bundle_chain (avoids needless native builds)",
        )
        self.assertIn("pinvou3-app/package.json", bundle_chain_paths)
        self.assertIn("pinvou3-app/package-lock.json", bundle_chain_paths)

    def test_macos_native_regression_legs_survived_the_mac_build_fold(self):
        # mac-build.yml was deleted in 2026-10 and its push-only coverage was
        # folded into macos-rust-check. Its old failure mode was silent: the
        # workflow kept "running" (cancel-failing) for weeks with zero
        # coverage. Pin each folded leg so removing one cannot go unnoticed.
        macos_job = _extract_job_block(self.pr_workflow, "macos-rust-check")
        # mac-build died inside its own 50-minute cap; the fold replaced it
        # with 180 and the 2026-10-15 re-scoping (release-fast smoke gated to
        # bundle_chain/rust_full/cli_rust pushes + release artifacts pruned
        # from the cache save) raised it to 240: the push legs had become the
        # merge-throughput bottleneck (p90 at 99% of the 180 cap, three
        # timeout kills in 13 days). Reverting to the default (360) or
        # deleting the cap burns a hung runner for hours — the exact waste
        # this PR removes. Anchored on the 4-space job-level line: a bare
        # substring is satisfied by 2400 or by a step-level 240 while the
        # job cap reverts.
        self.assertIn(
            "\n    timeout-minutes: 240\n", macos_job,
            "the macos-rust-check job cap must stay 240 at job level",
        )

        # Full native lib regression: push-only, serial threads, locked.
        # Comment-stripped: an if-line deleted but kept "alive" in a YAML
        # comment must not satisfy the gate.
        test_step = _without_yaml_comments(
            macos_job.split(
                "- name: macOS full lib tests", maxsplit=1
            )[1].split("\n      - name:", maxsplit=1)[0]
        )
        self.assertIn(
            "if: ${{ github.event_name == 'push' }}", test_step
        )
        self.assertIn(
            "cargo test --lib --features benchmark-hooks --locked -- --test-threads=1",
            test_step,
        )
        # Same silent-no-op guard as the PR leg's computer_use run: a
        # filterless suite that somehow runs zero tests must fail the push.
        self.assertIn("running [1-9][0-9]* tests?", test_step)

        # The universal build needs both darwin targets installed; dropping
        # this step resurfaces as MODULE/target errors on the first
        # bundle_chain push, weeks after the fold (same class as the npm
        # provisioning miss the review caught). The raw slice is computed
        # once here; the bundle_chain gate pin further down reuses it.
        dual_target_step = macos_job.split(
            "- name: Install both targets (universal bundle smoke, push only)",
            maxsplit=1,
        )[1].split("\n      - name:", maxsplit=1)[0]
        targets_step = _without_yaml_comments(dual_target_step)
        self.assertIn("github.event_name == 'push'", targets_step)
        self.assertIn(
            "rustup target add aarch64-apple-darwin x86_64-apple-darwin",
            targets_step,
        )

        # The release-fast compile smoke and the verify script stay push-only.
        # Since 2026-10-15 the smoke additionally requires one of the
        # bundle_chain/rust_full/cli_rust/knowledge_rust buckets:
        # bundle_chain is load-bearing (the bundle smoke below reuses this
        # step's aarch64 release-fast artifacts), rust_full/cli_rust mirror
        # the job's own PR-leg Rust routing, and knowledge_rust closes the
        # path-dep hole (src-tauri path-depends on pinvou-knowledge, whose
        # sources never match rust_full) — without them the smoke either
        # runs on every push (the merge-throughput bottleneck this
        # re-scoping removed) or stops running on merges that can break the
        # release-path compile. Extractions anchor on the EXACT pinned step
        # name line via _step_named: a decoy step whose name merely contains
        # a pinned name cannot capture the slice, and gutting or renaming
        # the real step fails closed (see PINNED_GATE_STEP_NAMES for the
        # paired line-exact uniqueness pin).
        release_fast = _without_yaml_comments(
            _step_named(macos_job, "Cargo build (release-fast smoke, push only)")
        )
        self.assertIn("github.event_name == 'push'", release_fast)
        # Pin the WHOLE gate expression, not its parts: bare-substring
        # bucket pins stay green when a never-matching conjunct (or a
        # typo'd ref pin) is appended to the folded if — the smoke would
        # silently stop running while every bucket substring is still
        # present. Normalize the value's whitespace and require the exact
        # token stream, accepting both the folded and the inline spelling
        # so a pure YAML reformat does not false-fail the pin.
        smoke_if = _step_if_tokens(release_fast)
        # Parens are padded before comparison: the folded scalar and an
        # inline one-liner tokenize parens differently while meaning the
        # same thing, and the exactness that matters is the conjunction
        # structure, not paren spacing.
        self.assertEqual(
            " ".join(
                smoke_if.replace("(", " ( ").replace(")", " ) ").split()
            ),
            "${{ github.event_name == 'push' && ( "
            "needs.changes.outputs.bundle_chain == 'true' || "
            "needs.changes.outputs.rust_full == 'true' || "
            "needs.changes.outputs.cli_rust == 'true' || "
            "needs.changes.outputs.knowledge_rust == 'true' ) }}",
            "the release-fast smoke gate must be exactly push && the four "
            "buckets — anything appended here silently skips the smoke",
        )
        self.assertIn(
            "cargo build --profile release-fast --target aarch64-apple-darwin --lib",
            release_fast,
        )
        # The release-profile artifacts must be pruned from the cache save:
        # they were the bulk of the namespace's measured 3.1GB standing
        # footprint (30% of the whole 10GB repo quota) and dead weight for
        # every PR leg. The prune must run under always() — cache-on-failure
        # saves failed runs too, so a failed run must not re-save the stale
        # release dirs. target/release-fast is the host-side dir cargo pairs
        # with every --target build; rust-cache keeps external-package units
        # there, so it needs pruning with the per-target dirs.
        prune_step = _without_yaml_comments(
            _step_named(
                macos_job,
                "Prune release artifacts before the cache save (push only)",
            )
        )
        # Exact-line if pin: a bare assertIn stays green when a
        # never-matching conjunct is appended (the prune silently stops
        # running and the release dirs re-land in the saved cache).
        self.assertIn(
            "if: ${{ always() && github.event_name == 'push' }}",
            [line.strip() for line in prune_step.splitlines()],
        )
        # Pin the deletion itself, not just the directory names: replacing
        # rm -rf with a no-op while keeping the four target strings would
        # keep every name pin green.
        prune_run = " ".join(
            prune_step.split("run: >-", 1)[1].split()
        )
        self.assertEqual(
            prune_run,
            "rm -rf target/release-fast target/aarch64-apple-darwin/release-fast "
            "target/x86_64-apple-darwin/release-fast target/universal-apple-darwin",
        )
        # The rm runs relative to the src-tauri workspace: repointing
        # working-directory (e.g. to ".") makes every target a no-op match
        # from the repo root while the command text stays byte-identical,
        # so the directory the command runs in is pinned too.
        self.assertIn(
            "working-directory: pinvou3-app/src-tauri",
            [line.strip() for line in prune_step.splitlines()],
        )
        # The prune only lands in the saved cache when the key generation
        # rotates: rust-cache skips the post-job save on an exact
        # primary-key hit, so a content-only prune can never replace the
        # pre-rotation fat entry. The -v2 suffix is that one-time rotation.
        # Comment-stripped: the rotation is load-bearing for the prune, so
        # a commented-out copy of the line must not satisfy the pin.
        stripped_macos = _without_yaml_comments(macos_job)
        self.assertEqual(stripped_macos.count("shared-key:"), 1)
        # Line-exact membership, not a substring: assertIn would also be
        # satisfied by a v22-style stretch (macos-rust-check-v22), which
        # rust-cache would mint under the v0-rust-macos-rust-check-v22-
        # series — a prefix janitor rule A3 never matches, silently
        # disarming the fat-save insurance for the prune invariant.
        self.assertIn(
            "shared-key: macos-rust-check-v2",
            [line.strip() for line in stripped_macos.splitlines()],
            "the rotation key must be the exact live line "
            "shared-key: macos-rust-check-v2",
        )
        verify_step = _without_yaml_comments(
            _step_named(
                macos_job,
                "Verify script (plist/usage-key/bundle targets checks, push only)",
            )
        )
        self.assertIn(
            "if: ${{ always() && github.event_name == 'push' }}",
            [line.strip() for line in verify_step.splitlines()],
        )
        self.assertIn("./scripts/run-mac-verify.sh --skip-test", verify_step)
        # The prune must run AFTER the verify step: run-mac-verify §7's
        # universal-bundle checks hard-fail on plist/ATS/locale/lipo defects
        # only when the bundle smoke's artifact exists (warn-only otherwise),
        # so a prune before verify silently disables them on every
        # bundle_chain push. The order reads the exact step-name lines: a
        # decoy step whose name merely contains a pinned name neither
        # satisfies nor disturbs the lookup, and a missing pinned name
        # fails closed.
        step_names = [name for name, _ in _steps_of(macos_job)]
        self.assertLess(
            step_names.index(
                "Verify script (plist/usage-key/bundle targets checks, push only)"
            ),
            step_names.index(
                "Prune release artifacts before the cache save (push only)"
            ),
        )

        # The computer_use filtered run yields to the full leg on push (the
        # full suite executes the same tests) and keeps guarding PR legs.
        computer_use = _without_yaml_comments(
            macos_job.split(
                "- name: macOS computer_use unit tests", maxsplit=1
            )[1].split("\n      - name:", maxsplit=1)[0]
        )
        self.assertIn("github.event_name != 'push'", computer_use)

        # The bundle smoke consumes node_modules (build.js resolves
        # @tauri-apps/cli from it and the beforeBuildCommand runs vite), so the
        # push-gated Node.js setup + npm ci steps must survive alongside it.
        # The 2026-10 review round caught the fold initially dropping them:
        # the first bundle_chain push would have died MODULE_NOT_FOUND while
        # every lock test stayed green.
        node_step = _without_yaml_comments(
            macos_job.split(
                "- name: Node.js (universal bundle smoke, push only)", maxsplit=1
            )[1].split("\n      - name:", maxsplit=1)[0]
        )
        self.assertIn(
            "github.event_name == 'push' && needs.changes.outputs.bundle_chain == 'true'",
            node_step,
            "node setup is only consumed by the bundle_chain-gated smoke; "
            "gating it the same way stops paying npm ci on unrelated pushes",
        )
        # 2026-12-11 (#973): the bundle smoke moved to node 26 alongside every
        # other frontend leg; the pin tracks the workflow quoting exactly.
        self.assertIn('node-version: "26"', node_step)
        self.assertIn(
            "cache-dependency-path: pinvou3-app/package-lock.json", node_step
        )
        npm_step = _without_yaml_comments(
            macos_job.split(
                "- name: Install frontend deps (universal bundle smoke, push only)",
                maxsplit=1,
            )[1].split("\n      - name:", maxsplit=1)[0]
        )
        self.assertIn(
            "github.event_name == 'push' && needs.changes.outputs.bundle_chain == 'true'",
            npm_step,
        )
        # The r8 wave routed the bounded install through
        # scripts/ci/npm-ci-bounded.sh — on this macOS leg a bare `timeout`
        # prefix exits 127 (the image ships no GNU timeout), so the helper
        # call IS the npm ci invocation; both forms satisfy the fold pin.
        self.assertRegex(npm_step, r"(npm ci|npm-ci-bounded\.sh)")
        # The dual rustup targets feed the same universal build (lipo needs
        # both arches); they are smoke-only provisioning too, so they carry
        # the identical gate — otherwise unrelated pushes pay rustup while
        # node/npm skip. `dual_target_step` is the same step's raw slice,
        # already extracted above for the darwin-targets pin.
        self.assertIn(
            "github.event_name == 'push' && needs.changes.outputs.bundle_chain == 'true'",
            dual_target_step,
        )
        self.assertIn(
            "rustup target add aarch64-apple-darwin x86_64-apple-darwin",
            dual_target_step,
        )
        # Provisioning must precede the smoke step in the job body.
        self.assertLess(
            macos_job.index("- name: Node.js (universal bundle smoke, push only)"),
            macos_job.index("- name: Tauri bundle smoke"),
        )

        # Deployment-target parity with the release job.
        self.assertIn('MACOSX_DEPLOYMENT_TARGET: "11.0"', macos_job)

    def test_cargo_deny_installs_stay_version_pinned(self):
        # cargo-deny is a hard dependency gate on three jobs (knowledge-rust,
        # rust-lint and cli-lint — the third added 2026-12-11, #973).
        # install-action defaults to the tool's latest
        # release when the version is unversioned, so an upstream CLI or
        # lint-semantics change would flip a hard gate nondeterministically
        # (same rationale as the cargo-shear pin). The three call sites keep
        # in sync by comment only, so pin the exact set of live cargo-deny
        # install lines across ALL workflow files; the value catcher is a
        # regex, so quoted or oddly-spelled values are still collected and
        # then fail the exact-set comparison: every spelling other than the
        # pinned version — unversioned, a drifted patch (0.20.21 passes a
        # count+prefix pin), a quoted value, an extra site in another
        # workflow — fails.
        deny_lines = []
        for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
            workflow = _without_yaml_comments(path.read_text(encoding="utf-8"))
            for line in workflow.splitlines():
                match = re.match(r"^\s*tool:\s*(.*cargo-deny.*)$", line)
                if match:
                    deny_lines.append((path.name, match.group(1).strip()))
        self.assertEqual(
            deny_lines,
            [("pr-check.yml", "cargo-deny@0.20.2")] * 3,
            "exactly the knowledge-rust, rust-lint and cli-lint call sites "
            "must install cargo-deny, all at exactly the pinned version, "
            "and no other workflow may install it at all",
        )

    def test_cargo_shear_hard_gate_pins_three_workspace_run_lines(self):
        # 2026-12-11 (#973): the shear hard-gate step was renamed and extended
        # to all three workspaces — that extension closed the gap that let
        # yanked p521 0.14.0 ride in the CLI lock. The routing test pins the
        # step NAME, but an edit that keeps the name and deletes the
        # `pinvou-cli` line re-opens the exact gap while every other pin
        # stays green. Pin the run lines themselves (and the pinned install
        # that feeds them), so dropping a workspace from the hard gate fails
        # here.
        rust_lint = _extract_job_block(
            _without_yaml_comments(self.pr_workflow), "rust-lint"
        )
        shear_step = _step_named(
            rust_lint, "cargo shear (hard gate, three workspaces)"
        )
        self.assertListEqual(
            [
                "cargo shear --deny-warnings pinvou3-app/src-tauri",
                "cargo shear --deny-warnings pinvou-knowledge",
                "cargo shear --deny-warnings pinvou-cli",
            ],
            [
                line.strip()
                for line in shear_step.splitlines()
                if line.strip().startswith("cargo shear")
            ],
            "the three-workspace shear hard gate must run over exactly the "
            "app, knowledge and CLI graphs — removing a line silently "
            "re-opens the lock-skew gap this step exists to close",
        )
        install_step = _step_named(rust_lint, "Install cargo-shear")
        self.assertIn("cargo-shear@1.14.0", install_step)
        # Provisioning must precede the gate it feeds.
        self.assertLess(
            rust_lint.index("- name: Install cargo-shear"),
            rust_lint.index("- name: cargo shear (hard gate, three workspaces)"),
        )

    def test_cli_dependencies_filter_and_deny_wiring_is_pinned(self):
        # 2026-12-11 (#973): cli-lint gained the cargo-deny pair gated on a
        # new `cli_dependencies` paths-filter output. The job-level `if:` is
        # pinned verbatim by GATE_JOB_LEVEL_IFS; this test pins the wiring
        # that feeds it — the output mapping and the filter group's
        # membership — because deleting either makes `cli_dependencies`
        # permanently empty: the deny gate then never fires on
        # dependency-policy-only PRs while every other pin stays green.
        changes = _without_yaml_comments(_changes_block(self.pr_workflow))
        self.assertIn(
            "cli_dependencies: ${{ steps.filter.outputs.cli_dependencies }}",
            changes,
            "the output mapping must exist or the filter can never gate "
            "cli-lint's deny pair",
        )
        cli_paths = _dorny_filter_group(changes, "cli_dependencies")
        for entry in (
            "- 'scripts/guard-webpki-roots-exception.py'",
            "- 'scripts/tests/test_webpki_roots_exception.py'",
            "- 'pinvou-cli/Cargo.toml'",
            "- 'pinvou-cli/Cargo.lock'",
            "- 'pinvou3-app/src-tauri/deny.toml'",
            "- '.github/workflows/pr-check.yml'",
        ):
            self.assertIn(entry, cli_paths)
        cli_lint = _extract_job_block(
            _without_yaml_comments(self.pr_workflow), "cli-lint"
        )
        deny_condition = "needs.changes.outputs.cli_dependencies == 'true'"
        for step_name in (
            "cargo-deny",
            "Python for dependency exception guard",
            "cargo deny check",
        ):
            self.assertIn(
                deny_condition,
                _step_named(cli_lint, step_name),
                f"the {step_name!r} step must stay gated on cli_dependencies; "
                "ungating it makes dependency-policy PRs pay the resolve on "
                "every unrelated change",
            )
        deny_check = _step_named(cli_lint, "cargo deny check")
        self.assertIn(
            "python3 scripts/guard-webpki-roots-exception.py", deny_check
        )
        self.assertIn(
            "cargo deny --locked --manifest-path pinvou-cli/Cargo.toml "
            "--config pinvou3-app/src-tauri/deny.toml check advisories "
            "licenses bans sources",
            deny_check,
            "the CLI deny scan must keep the guard-first, --locked, shared-"
            "config shape of the other two deny legs",
        )

    def test_macos_lld_linker_wiring_is_pinned(self):
        # The mac leg's lld linker wiring is easy to lose silently: a dropped
        # env line, a job-level leak into the release legs, or a replaced
        # RUSTFLAGS write all fail no build. The probe cannot self-validate
        # these static pieces, so pin them:
        # - the linker env applied per step to exactly the three
        #   dev-profile test legs (the linux leg pins its own
        #   RUSTFLAGS/DEV_DEBUG exactly; mirror that here),
        # - the job-level env staying free of the linker: the folded
        #   push-only release-fast/bundle legs ship artifacts and are
        #   outside the validated scope, so they must keep default Apple
        #   ld linking,
        # - the probe emitting a step output instead of GITHUB_ENV, so
        #   nothing downstream inherits the probed linker by default,
        # - no global RUSTFLAGS write: the obsolete strip workaround is
        #   removed with the pinned toolchain fix, and a global write could
        #   re-propagate the probe's flags onto the release legs,
        # - the probe staying before the cache step, so a toolchain without
        #   a usable lld fails in seconds ahead of any cache restore or
        #   build work (cargo fingerprints inside target/, not the cache
        #   key, keep the lld-built artifacts consistent).
        macos_job = _extract_job_block(self.pr_workflow, "macos-rust-check")

        # No linker env at job level (comments excluded: they document
        # the scoping and legitimately name the variables).
        job_env = _without_yaml_comments(
            macos_job.split("\n    env:", maxsplit=1)[1].split(
                "\n    steps:", maxsplit=1
            )[0]
        )
        self.assertNotIn("CARGO_PROFILE_DEV_LTO", job_env)
        self.assertNotIn("RUSTFLAGS", job_env)

        # Per-step application to the three dev-profile test legs, identical
        # across them so target/debug artifacts stay incrementally reusable.
        test_leg_names = (
            "- name: macOS Rust all-targets check",
            "- name: macOS computer_use unit tests",
            "- name: macOS full lib tests (native regression, push only)",
        )
        for step_name in test_leg_names:
            body = macos_job.split(step_name, maxsplit=1)[1].split(
                "\n      - name:", maxsplit=1
            )[0]
            self.assertIn('CARGO_PROFILE_DEV_LTO: "thin"', body, step_name)
            self.assertIn(
                "RUSTFLAGS: ${{ steps.mac_lld_probe.outputs.flags }}",
                body,
                step_name,
            )

        # The probe emits a step output, not GITHUB_ENV: nothing between the
        # probe and the consuming test steps — nor the release legs below —
        # may inherit the probed linker silently.
        probe_step = macos_job.split(
            "- name: Probe and export the macOS lld link flags", maxsplit=1
        )[1].split("\n      - name:", maxsplit=1)[0]
        self.assertIn("id: mac_lld_probe", probe_step)
        self.assertIn('echo "flags=$flags" >> "$GITHUB_OUTPUT"', probe_step)
        self.assertIn('echo "probed RUSTFLAGS=$flags"', probe_step)
        self.assertNotIn("$GITHUB_ENV", probe_step)
        self.assertLess(
            macos_job.index("- name: Probe and export the macOS lld link flags"),
            macos_job.index("uses: Swatinem/rust-cache@v2"),
        )

        # Release builds use the profile's strip policy now that the pinned
        # toolchain includes the Mach-O fix. No step may export RUSTFLAGS
        # globally and accidentally carry the dev linker into those builds.
        self.assertNotIn("- name: macOS 27+ strip workaround", macos_job)
        for line in _without_yaml_comments(macos_job).splitlines():
            if "GITHUB_ENV" in line:
                self.assertNotIn("RUSTFLAGS", line)

        # The push-only release legs carry no linker env of their own.
        for step_name in (
            "- name: Cargo build (release-fast",
            "- name: Tauri bundle smoke",
        ):
            body = macos_job.split(step_name, maxsplit=1)[1].split(
                "\n      - name:", maxsplit=1
            )[0]
            self.assertNotIn("RUSTFLAGS", body, step_name)
            self.assertNotIn("CARGO_PROFILE_DEV_LTO", body, step_name)

    def test_relay_test_keeps_the_ten_minute_cap_that_justifies_draft_runs(self):
        # Running relay-test on drafts is justified by its 10-minute cap
        # (the job-level if comment and GATE_JOB_LEVEL_IFS say so); a
        # silent bump would invalidate that tradeoff with no red.
        job = self.pr_workflow.split(
            "\n  relay-test:", maxsplit=1
        )[1].split("\n  release-contract-test:", maxsplit=1)[0]
        self.assertIn("timeout-minutes: 10", job)

    def test_main_rust_caches_save_on_failure_and_rust_test_keeps_targets(self):
        # cache-on-failure keeps one failed main run from stranding a
        # namespace cold — mac-build's exact death loop (evicted once, then
        # save-on-success-only kept it cold forever). Saves stay main-only
        # (rust-cache's post step also requires save-if), so PR runs never
        # write caches. rust-test's target cache stays re-enabled: the
        # 2026-08-29/30 restored-target runner deaths were root-caused to
        # runner RAM and absorbed by the zram+swap layers (maintainer
        # ruling, recorded at the cache step) — dropping targets again is a
        # policy change, not cleanup, and must revisit this pin.
        for job_name, end_marker in (
            ("windows-rust-test", "\n  macos-rust-check:"),
            ("macos-rust-check", "\n  windows-codex-runtime-test:"),
            # Round-49 review: macos-cli-check joined the flag in round-48
            # (same main-only namespace death-loop exposure) but not this
            # pin — the flag could be dropped with the suite green.
            ("macos-cli-check", "\n  required-gate:"),
            # Round-51 review: cli-lint joined the flag for the same
            # "one failed main push drops the namespace fully cold" reason
            # as its siblings; pin it so it cannot rot the same way.
            ("cli-lint", "\n  windows-rust-test:"),
            # 2026-10 audit followups (PR #745): knowledge-rust/rust-lint/
            # cli-test joined the flag when their main-push unconditional
            # runs landed — same "one failed main push drops the namespace
            # fully cold" exposure; pin them so they cannot rot the same way.
            ("knowledge-rust", "\n  rust-lint:"),
            ("rust-lint", "\n  rust-test:"),
            ("cli-test", "\n  cli-lint:"),
        ):
            job = self.pr_workflow.split(
                f"\n  {job_name}:", maxsplit=1
            )[1].split(end_marker, maxsplit=1)[0]
            cache_step = _without_yaml_comments(
                job.split("uses: Swatinem/rust-cache@v2", maxsplit=1)[1].split(
                    "\n      - name:", maxsplit=1
                )[0]
            )
            self.assertIn("cache-on-failure: true", cache_step, job_name)
            self.assertIn("refs/heads/main", cache_step, job_name)
        rust_test_job = self.pr_workflow.split(
            "\n  rust-test:", maxsplit=1
        )[1].split("\n  cli-test:", maxsplit=1)[0]
        rust_test_cache_blocks = [
            _without_yaml_comments(
                rust_test_job[match.end() :].split("\n      - name:", maxsplit=1)[0]
            )
            for match in re.finditer(
                r"uses: Swatinem/rust-cache@v2", rust_test_job
            )
        ]
        # rust-test restores exactly one cache: its own rust-test-v2
        # namespace, saved on main only and read-only elsewhere. Any second
        # block is a new policy decision and must be pinned here (a lint
        # warm restore was evaluated and rejected: the lint job compiles
        # without this job's dev-profile overrides, so its target/ cannot
        # satisfy test-build fingerprints, and its ~/.cargo half is already
        # covered by this restore's prefix fallback).
        self.assertEqual(
            len(rust_test_cache_blocks), 1,
            "rust-test must have exactly one rust-cache step",
        )
        rust_test_cache = rust_test_cache_blocks[0]
        self.assertIn("workspaces: pinvou3-app/src-tauri", rust_test_cache)
        self.assertIn("shared-key: rust-test-v2", rust_test_cache)
        self.assertIn("cache-on-failure: true", rust_test_cache)
        self.assertIn("refs/heads/main", rust_test_cache)
        # The re-enable is the absence of the old cache-targets: false
        # (rust-cache's default keeps target artifacts). Comments stripped:
        # the decision record above mentions the old value historically.
        self.assertNotIn("cache-targets:", rust_test_cache)

    def test_dev_profile_o0_guard_stays_on_all_three_heavy_legs(self):
        # rust-test's codewhale-tui dev-O0 memory guard defuses the
        # documented ~7 GB single-rustc dev thin-LTO OOM; the 2026-10 audit
        # followups (PR #745) ported it to the 7 GB no-swap macOS runner
        # beside the existing Windows twin. The override is a silent policy
        # knob — dropping a leg's step or gutting the TOML section
        # resurfaces the cold-run OOM with no runtime error — so pin the
        # shared payload in every leg. Windows speaks pwsh (Add-Content
        # here-string), the others a bash heredoc; the TOML section is the
        # contract they share. Judged on comment-stripped text: commenting
        # the TOML section out is inert in the written config.toml and must
        # red this pin exactly like deletion (round-3 review of PR #745).
        for job_name, end_marker in (
            ("rust-test", "\n  cli-test:"),
            ("windows-rust-test", "\n  macos-rust-check:"),
            ("macos-rust-check", "\n  windows-codex-runtime-test:"),
        ):
            job = _without_yaml_comments(
                self.pr_workflow.split(f"\n  {job_name}:", maxsplit=1)[1].split(
                    end_marker, maxsplit=1
                )[0]
            )
            self.assertIn("codewhale-tui O0", job, job_name)
            self.assertIn("[profile.dev.package.codewhale-tui]", job, job_name)
            self.assertIn("opt-level = 0", job, job_name)
        # The bash twins append to the cargo-home config; rust-cache's
        # cachePaths never include config.toml, so warm runs cannot
        # accumulate duplicate TOML tables.
        for job_name, end_marker in (
            ("rust-test", "\n  cli-test:"),
            ("macos-rust-check", "\n  windows-codex-runtime-test:"),
        ):
            job = _without_yaml_comments(
                self.pr_workflow.split(f"\n  {job_name}:", maxsplit=1)[1].split(
                    end_marker, maxsplit=1
                )[0]
            )
            self.assertIn(
                'config="${CARGO_HOME:-$HOME/.cargo}/config.toml"',
                job,
                job_name,
            )

    def test_frontend_test_webui_smoke_reuses_the_prebuilt_dist(self):
        # frontend-test builds the web dist unconditionally (the web index
        # contract test only covers it when it exists), so the diff-selected
        # test:webui smoke must reuse that dist via PINVOU_WEBUI_SKIP_BUILD=1
        # instead of paying a second identical vite build. Both smoke steps —
        # the PR-selected and the merge-group one — must keep the env: a
        # dropped step silently reintroduces the duplicate build.
        # Comment-stripped: commenting one of the two live lines must not
        # keep the count at 2 (round-3 review of PR #745).
        frontend = _without_yaml_comments(
            self.pr_workflow.split("\n  frontend-test:", maxsplit=1)[1].split(
                "\n  relay-test:", maxsplit=1
            )[0]
        )
        self.assertEqual(
            frontend.count('PINVOU_WEBUI_SKIP_BUILD: "1"'),
            2,
            "both webui smoke steps must set PINVOU_WEBUI_SKIP_BUILD=1",
        )

    def test_release_checkouts_never_persist_credentials(self):
        # release-packages 的 header 承诺 checkout 后不保留凭据。构建 job 的
        # 子模块在 checkout 内部用 token 初始化,之后的运行时仓库按锁定
        # gitlink 匿名拉取(Windows 先行验证);PR #745 补齐其余四腿,这里把
        # 每个 checkout(含 gate 的纯文件级比对)钉住,凭据策略不得回退。
        workflow = (ROOT / ".github/workflows/release-packages.yml").read_text(
            encoding="utf-8"
        )
        for job_name, end_marker in (
            ("check-version-bump", "\n  build-linux-x64:"),
            ("build-linux-x64", "\n  build-linux-arm64:"),
            ("build-linux-arm64", "\n  build-linux-loongarch64:"),
            ("build-linux-loongarch64", "\n  build-windows-x64:"),
            ("build-windows-x64", "\n  build-macos-universal:"),
            ("build-macos-universal", None),
        ):
            job = workflow.split(f"\n  {job_name}:", maxsplit=1)[1]
            if end_marker is not None:
                job = job.split(end_marker, maxsplit=1)[0]
            checkout = job.split("uses: actions/checkout@v7", maxsplit=1)[1].split(
                "\n      - name:", maxsplit=1
            )[0]
            # Comment-stripped: a commented-out live line must not satisfy
            # the pin (same live-config rule as _without_yaml_comments users
            # elsewhere in this file).
            self.assertIn(
                "persist-credentials: false",
                _without_yaml_comments(checkout),
                job_name,
            )
        # The gate compares VERSION files only: no submodules, depth 1 — a
        # future git-history-reading step must not silently need depth 0.
        gate = workflow.split("\n  check-version-bump:", maxsplit=1)[1].split(
            "\n  build-linux-x64:", maxsplit=1
        )[0]
        gate_checkout = gate.split("uses: actions/checkout@v7", maxsplit=1)[1].split(
            "\n      - name:", maxsplit=1
        )[0]
        live_gate_checkout = _without_yaml_comments(gate_checkout)
        self.assertIn("\n          fetch-depth: 1\n", live_gate_checkout)
        self.assertNotIn("submodules:", live_gate_checkout)

    def test_quota_and_toolchain_hardening_stays_pinned(self):
        # 2026-10 audit hardening. Each item is a silent policy change (quota
        # weight or toolchain drift) if removed, with no runtime error to
        # expose it — so each is pinned:
        # - CARGO_INCREMENTAL=0 repo-wide: incremental artifacts are pure
        #   cache-bloat on ephemeral runners under the 10GB quota.
        # - knowledge-rust drops its target cache (workspace compiles cold
        #   inside its 30-minute cap); only ~/.cargo is cached.
        # - The CodeWhale Windows regression resolves its toolchain via the
        #   same rust-toolchain.toml-derived resolution as every other leg
        #   (RUSTUP_TOOLCHAIN beats the directory override file).
        # - Both Cargo.lock drift guards fail loud when a cargo invocation
        #   regenerated a lockfile instead of honoring it (--locked parity).
        self.assertIn('CARGO_INCREMENTAL: "0"', self.pr_workflow)

        knowledge_job = _extract_job_block(self.pr_workflow, "knowledge-rust")
        knowledge_cache = _without_yaml_comments(
            knowledge_job.split(
                "uses: Swatinem/rust-cache@v2", maxsplit=1
            )[1].split("\n      - name:", maxsplit=1)[0]
        )
        self.assertIn("cache-targets: false", knowledge_cache)

        windows_rust_job = _extract_job_block(
            self.pr_workflow, "windows-rust-test"
        )
        self.assertIn(
            "RUSTUP_TOOLCHAIN: ${{ steps.pinned_toolchain.outputs.version }}",
            _without_yaml_comments(windows_rust_job),
        )

        for job_name, end_marker in (
            ("knowledge-rust", "\n  rust-lint:"),
            ("rust-lint", "\n  rust-test:"),
        ):
            job = self.pr_workflow.split(
                f"\n  {job_name}:", maxsplit=1
            )[1].split(end_marker, maxsplit=1)[0]
            self.assertIn(
                "Cargo.lock drift guard", job, job_name,
            )
            self.assertIn(
                "git diff --exit-code -- '**/Cargo.lock'", job, job_name,
            )

    def test_connector_darwin_x64_executes_on_intel(self):
        # darwin-x64 verifies the pinned x86_64 connector CLIs by EXECUTING
        # them. On the arm64 image that step was skipped (can_run: false),
        # leaving sha256/file checks only — a hash-matching but broken binary
        # shipped green. macos-15-intel is the Intel image (sunset ~2027 with
        # the macos-15 generation; the re-homing note lives in the matrix).
        workflow = (
            ROOT / ".github/workflows/connector-verify.yml"
        ).read_text(encoding="utf-8")
        darwin_x64 = workflow.split(
            "- platform: darwin-x64", maxsplit=1
        )[1].split("- platform:", maxsplit=1)[0]
        self.assertIn("runs-on: macos-15-intel", darwin_x64)
        self.assertIn("can_run: true", darwin_x64)
        # The arm64 leg keeps executing on the arm64 image (no coverage lost).
        darwin_arm64 = workflow.split(
            "- platform: darwin-arm64", maxsplit=1
        )[1].split("- platform:", maxsplit=1)[0]
        self.assertIn("runs-on: macos-15", darwin_arm64)
        self.assertIn("can_run: true", darwin_arm64)

    def test_wrapper_smoke_routes_merge_groups_before_platform_matrix(self):
        # rustc-wrapper-smoke must first pass the paths-filter gate before
        # entering the three-platform matrix, so wrapper-unrelated PRs do not
        # run the full three-platform smoke.
        # Folded in from scripts/tests/test_ci_trigger_routing_policy.py.
        workflow = (
            ROOT / ".github/workflows/rustc-wrapper-smoke.yml"
        ).read_text(encoding="utf-8")
        trigger = workflow.split("\non:", maxsplit=1)[1].split(
            "\npermissions:", maxsplit=1
        )[0]
        pull_request = trigger.split("\n  pull_request:", maxsplit=1)[1].split(
            "\n  merge_group:", maxsplit=1
        )[0]
        push = trigger.split("\n  push:", maxsplit=1)[1]
        changes = workflow.split("\n  changes:", maxsplit=1)[1].split(
            "\n  smoke:", maxsplit=1
        )[0]
        smoke = workflow.split("\n  smoke:", maxsplit=1)[1]

        self.assertIn("merge_group:", trigger)
        self.assertIn("push:", trigger)
        self.assertIn("paths:", trigger)
        workflow_path = "'.github/workflows/rustc-wrapper-smoke.yml'"
        self.assertIn(workflow_path, pull_request)
        self.assertIn(workflow_path, push)
        self.assertIn(workflow_path, changes)
        self.assertIn("uses: dorny/paths-filter@v4", changes)
        self.assertIn("wrapper: ${{ steps.filter.outputs.wrapper }}", changes)
        self.assertIn("needs: changes", smoke)
        self.assertIn("if: ${{ needs.changes.outputs.wrapper == 'true' }}", smoke)
        self.assertIn("os: [macos-15, ubuntu-22.04, windows-latest]", smoke)
        # The 2026-10 concurrency fix: only PR runs cancel each other; queue
        # entries and main pushes must never cancel (queue entries carry the
        # required-check contexts the merge queue waits on). Both jobs get
        # explicit caps instead of the 360-minute workflow default.
        self.assertIn(
            "cancel-in-progress: ${{ github.event_name == 'pull_request' }}",
            workflow,
        )
        self.assertIn("timeout-minutes: 10", changes)
        self.assertIn("timeout-minutes: 20", smoke)




class ReleaseDiskAndImagePolicyTests(unittest.TestCase):
    """Guard for release-build disk preparation and the single-image convention (backported from private-repo #1112 on 2026-09-16)."""

    def setUp(self):
        self.release_workflow = (ROOT / ".github/workflows/release-packages.yml").read_text(
            encoding="utf-8"
        )

    def test_release_linux_build_jobs_prepare_disk_and_prune_apt(self):
        # Release build jobs (single-disk hosted runner; with the old 16G
        # /mnt swapfile in place x64 builds had only ~13-14G free) must clean
        # up unused preinstalled SDKs before toolchains/caches/dependencies
        # hit the disk, and run autoremove + clean after installing system
        # deps; otherwise a cold compile has filled the disk (ENOSPC, since
        # 2026-09-13).
        blocks = re.split(
            r"\n  (?=[A-Za-z0-9_-]+:\s*$)", self.release_workflow, flags=re.MULTILINE
        )
        for job_id in ("build-linux-x64", "build-linux-arm64"):
            job = next(
                (b for b in blocks if b.strip().startswith(f"{job_id}:")), None
            )
            self.assertIsNotNone(job, f"release job '{job_id}' not found")
            self.assertIn("python3 scripts/ci-rust-disk.py", job)
            self.assertIn("--min-free-gib 24", job)
            # Disk preparation must run before setup-node (the aggressive tier
            # deletes /opt/hostedtoolcache, and setup-node would re-download
            # Node afterwards) and before the toolchain lands, so the
            # free-space gate measures the disk the cold build actually
            # gets. (The release jobs no longer restore a rust-cache —
            # removed 2026-10-15, see test_release_cache_policy — so there is
            # no cache-restore ordering left to pin.)
            self.assertLess(
                job.index("python3 scripts/ci-rust-disk.py"),
                job.index("uses: actions/setup-node"),
            )
            self.assertLess(
                job.index("python3 scripts/ci-rust-disk.py"),
                job.index("uses: dtolnay/rust-toolchain"),
            )
            self.assertIn("sudo apt-get autoremove -y --purge", job)
            self.assertIn("sudo apt-get clean", job)
        x64 = next(b for b in blocks if b.strip().startswith("build-linux-x64:"))
        arm64 = next(b for b in blocks if b.strip().startswith("build-linux-arm64:"))
        self.assertIn("--aggressive", x64)
        self.assertNotIn("--aggressive", arm64)

    def test_all_linux_jobs_pin_the_release_runner_image(self):
        # Image versions never drift (single-image convention): every
        # workflow's Linux runner must match the release build baseline
        # (ubuntu-22.04 / ubuntu-22.04-arm). Release binaries link against the
        # build host's glibc, so tests and checks must run on the same system
        # as the release build; image upgrades must be coordinated across the
        # whole repo at once — rolling images like ubuntu-latest and per-job
        # version bumps are forbidden.
        # Strip full-line YAML comments before scanning: version mentions
        # inside full-line comments (e.g. migration notes) must not trip the
        # image rules. Note that the ubuntu-latest ban still scans the
        # remaining text, including inline trailing comments — keep such
        # notes on their own comment lines.
        allowed = {"ubuntu-22.04", "ubuntu-22.04-arm"}
        workflows = sorted(
            list((ROOT / ".github/workflows").glob("*.yml"))
            + list((ROOT / ".github/workflows").glob("*.yaml"))
        )
        self.assertTrue(workflows, "no workflow files found under .github/workflows")
        for workflow in workflows:
            text = _without_yaml_comments(workflow.read_text(encoding="utf-8"))
            self.assertNotIn(
                "ubuntu-latest",
                text,
                f"{workflow.name}: ubuntu-latest is a rolling image and violates"
                " the single-image convention; pin it to ubuntu-22.04 like the"
                " release build",
            )
            for image in sorted(set(re.findall(r"ubuntu-\d+\.\d+(?:-arm)?", text))):
                self.assertIn(
                    image,
                    allowed,
                    f"{workflow.name}: Linux image '{image}' diverges from the"
                    " release baseline; image upgrades must happen repo-wide"
                    " at once",
                )

    def test_audited_redundant_apt_packages_stay_pruned(self):
        # 2026-09-15 per-package probe audit verdict (simulate installing each
        # package alone; if the installed set is unchanged the package is
        # redundant): libgtk-3-dev/libsoup-3.0-dev/libx11-dev/libxi-dev/
        # libxtst-dev are all pulled in transitively by the hard dependency
        # chain of libwebkit2gtk-4.1-dev, and the build does not need
        # librsvg2-dev (Cargo has no rsvg crate). Any workflow adding them
        # back to an install list would slow dependency installation and eat
        # the single-disk runner's build disk. The guard scans the full text
        # with comments stripped: audit comments may mention these names, but
        # their appearance in non-comment text is rejected (including
        # multi-line continuations).
        redundant = (
            "libgtk-3-dev",
            "libsoup-3.0-dev",
            "librsvg2-dev",
            "libx11-dev",
            "libxi-dev",
            "libxtst-dev",
        )
        workflows = sorted(
            list((ROOT / ".github/workflows").glob("*.yml"))
            + list((ROOT / ".github/workflows").glob("*.yaml"))
        )
        self.assertTrue(workflows, "no workflow files found under .github/workflows")
        for workflow in workflows:
            text = _without_yaml_comments(workflow.read_text(encoding="utf-8"))
            for package in redundant:
                self.assertNotIn(
                    package,
                    text,
                    f"{workflow.name}: audited redundant apt package '{package}'"
                    " must not be added back (pulled in transitively by"
                    " libwebkit2gtk-4.1-dev or not needed by the build)",
                )


@unittest.skipUnless(shutil.which("bash"), "bash is required to run the script")
@unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0,
                 "the host-touching script must not be exercised as root")
class CiMemorySetupRepairBehaviorTests(unittest.TestCase):
    """Behavior-level regression tests for repair_dpkg_state (pinvou3 #2211
    review round 3, ported 2026-11-02; run against the original design's
    in-flow call after the capped module install, with the EXIT trap as
    backstop).

    The contract text pins can stay green even with the repair function body
    emptied (comments kept), so this class runs the real script end-to-end
    with stubs (only the root guard neutralized), compressing the 40s
    lock-wait budget to milliseconds via a fake clock and fake sleep.
    Coverage: busy-lock fast fails retried on the clock, in-budget (>20s)
    release repaired in place by the in-flow round, over-budget release
    caught by the EXIT re-entry (which re-runs the gate with a fresh
    budget), real failures stopping early without burning the budget in
    each round, clean state never invoking configure, journal-only and
    unavailable-audit states both entering repair. When the production
    repair behavior breaks (function body emptied etc.), this class must
    turn red.
    """

    # Fake-clock base: the script takes no real sleep between start and the
    # repair, so the stub clock still sits at this value there.
    BASE = 1000000000

    @classmethod
    def setUpClass(cls):
        cls.src = (ROOT / "scripts" / "ci-memory-setup.sh").read_text(encoding="utf-8")
        guard = "if [[ ${EUID} -ne 0 ]]; then"
        if guard not in cls.src:
            raise AssertionError("root guard drifted; the behavior harness must be updated")

    def setUp(self):
        tmp = Path(tempfile.mkdtemp(prefix="memory-setup-repair-"))
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        self.state = tmp / "state"
        self.state.mkdir()
        self.bin = tmp / "bin"
        self.bin.mkdir()
        self.updates = tmp / "updates"
        self.updates.mkdir()
        self.clock = self.state / "clock"
        self.clock.write_text(str(self.BASE))
        for name, body in self.STUBS.items():
            stub = self.bin / name
            stub.write_text(body)
            stub.chmod(0o755)

    # dpkg stub behavior: --audit reports dirty/unavailable per
    # state/audit-dirty and state/audit-fail; --configure -a fast-fails with
    # a busy lock (rc 2) before release-at, slow-fail simulates a real
    # failure (advances the fake clock by 30s, rc 1); success cleans the
    # dirty markers and the leftover journal, mirroring the converged state
    # after a real dpkg repair.
    STUBS = {
        "date": """#!/usr/bin/env bash
# Fake clock: the script only ever asks for +%s (epoch seconds).
if [[ ${1:-} == "+%s" ]]; then
  cat "$REPAIR_TEST_STATE/clock"
  exit 0
fi
exit 0
""",
        "sleep": """#!/usr/bin/env bash
# Fake sleep: advance the fake clock instead of really sleeping.
case ${1:-} in
  (*[!0-9]*|"") exit 0 ;;
esac
echo $(( $(cat "$REPAIR_TEST_STATE/clock") + $1 )) > "$REPAIR_TEST_STATE/clock"
""",
        "timeout": """#!/usr/bin/env bash
# run_to invokes `timeout -k 15 SECS CMD...`; pass-through keeps the call
# shape while the fake clock governs all timing.
shift 3
exec "$@"
""",
        "sysctl": """#!/usr/bin/env bash
exit 0
""",
        "modprobe": """#!/usr/bin/env bash
echo "modprobe: FATAL: Module zram not found in directory /lib/modules/$(uname -r)" >&2
exit 1
""",
        "apt-get": """#!/usr/bin/env bash
# The capped module-install path invokes this twice (update + install);
# both fail instantly on a busy dpkg lock, mirroring the hosted-image
# behavior the repair below exists to clean up.
echo "E: could not get lock /var/lib/dpkg/lock-frontend - open" >&2
exit 100
""",
        "swapon": """#!/usr/bin/env bash
case ${1:-} in
  (--show*) exit 0 ;;
esac
echo "swapon: ${1:-}: Invalid argument" >&2
exit 1
""",
        "swapoff": """#!/usr/bin/env bash
exit 1
""",
        "findmnt": """#!/usr/bin/env bash
exit 1
""",
        "df": """#!/usr/bin/env bash
exit 1
""",
        "fallocate": """#!/usr/bin/env bash
exit 1
""",
        "mkswap": """#!/usr/bin/env bash
exit 1
""",
        "dpkg": """#!/usr/bin/env bash
state="${REPAIR_TEST_STATE:?}"
echo "dpkg $* @$(cat "$state/clock")" >> "$state/dpkg-calls.log"
if [[ ${1:-} == --audit ]]; then
  if [[ -f "$state/audit-fail" ]]; then
    exit 42
  fi
  if [[ -f "$state/audit-dirty" ]]; then
    echo "The following packages have been kept back:"
    echo "  linux-image-6.8.0-999-generic"
  fi
  exit 0
fi
if [[ ${1:-} == --configure ]]; then
  if [[ -f "$state/release-at" ]]; then
    now="$(cat "$state/clock")"
    if (( now < $(cat "$state/release-at") )); then
      echo "dpkg frontend lock was locked by another process with pid 2374" >&2
      exit 2
    fi
  fi
  if [[ -f "$state/slow-fail" ]]; then
    now="$(cat "$state/clock")"
    echo $(( now + 30 )) > "$state/clock"
    echo "dpkg: error processing archive" >&2
    exit 1
  fi
  rm -f "$state/audit-dirty" "$state/audit-fail"
  if [[ -n ${PINVOU3_CI_DPKG_UPDATES_DIR:-} ]]; then
    rm -f "${PINVOU3_CI_DPKG_UPDATES_DIR}"/[0-9]* 2>/dev/null
  fi
  exit 0
fi
exit 0
""",
    }

    def _configure_calls(self):
        log = self.state / "dpkg-calls.log"
        if not log.exists():
            return []
        return [line for line in log.read_text().splitlines() if "--configure" in line]

    def _run_script(self):
        env = dict(os.environ)
        env["PATH"] = f"{self.bin}{os.pathsep}{env.get('PATH', '')}"
        env["REPAIR_TEST_STATE"] = str(self.state)
        env["PINVOU3_CI_DPKG_UPDATES_DIR"] = str(self.updates)
        env.pop("GITHUB_ACTIONS", None)
        # The behavior harness must take the hosted main path: the production
        # script safely exits early on RUNNER_ENVIRONMENT=self-hosted before
        # installing the repair/traps (preserving administrator-provisioned
        # memory), and that early exit itself is not under regression here.
        # If the outer self-hosted environment leaked in (on a self-hosted
        # runner this is exactly what happens), the behavior tests would see
        # zero configure calls and spin empty. Pin hosted explicitly so the
        # production early-exit branch stays unaffected.
        env["RUNNER_ENVIRONMENT"] = "github-hosted"
        script = self.state / "ci-memory-setup.sh"
        script.write_text(self.src.replace(
            "if [[ ${EUID} -ne 0 ]]; then", "if [[ 0 -ne 0 ]]; then"
        ))
        proc = subprocess.run(
            ["bash", str(script)], capture_output=True, text=True, env=env, timeout=60,
        )
        self.assertEqual(proc.returncode, 0, f"script failed; stderr:\n{proc.stderr}")
        return proc

    def test_busy_lock_released_after_25s_is_repaired_in_exit_round(self):
        # Review-round-3 regression: a busy lock released after ~25s must be
        # waited out on the clock and repaired at the release point, not
        # given up on after ~10s like a fixed 3x5s retry would. The in-flow
        # round (after the capped install attempt) repairs in place; the
        # EXIT re-entry re-checks the now-clean state and adds zero calls.
        (self.state / "audit-dirty").write_text("1")
        (self.state / "release-at").write_text(str(self.BASE + 25))
        proc = self._run_script()
        calls = self._configure_calls()
        # Attempts land on fake clock 0,5,10,15,20,25 — the 25s one finds
        # the lock released and succeeds.
        self.assertEqual(len(calls), 6, calls)
        self.assertIn("dpkg admin state repaired (configure attempt 6)", proc.stdout)
        self.assertNotIn("did not succeed", proc.stderr)

    def test_lock_held_past_budget_gives_up_loudly(self):
        (self.state / "audit-dirty").write_text("1")
        (self.state / "release-at").write_text(str(self.BASE + 45))
        proc = self._run_script()
        calls = self._configure_calls()
        # The in-flow round attempts at 0..40 = 9 calls, then gives up
        # loudly with the still-dirty audit; the EXIT re-entry restarts the
        # gate with a fresh 40s budget and attempts at 40,45 — the 45s one
        # finds the lock released and repairs (configure attempt 2).
        self.assertEqual(len(calls), 11, calls)
        self.assertTrue(
            all(int(c.rsplit("@", 1)[1]) <= self.BASE + 45 for c in calls), calls,
        )
        self.assertIn("dpkg --configure -a did not succeed", proc.stderr)
        self.assertIn("dpkg --audit still reports", proc.stderr)
        self.assertIn("dpkg admin state repaired (configure attempt 2)", proc.stdout)

    def test_real_configure_failure_stops_early_without_burning_the_budget(self):
        (self.state / "audit-dirty").write_text("1")
        (self.state / "slow-fail").write_text("1")
        proc = self._run_script()
        calls = self._configure_calls()
        # An attempt that itself ran 30s and still failed = a real error;
        # waiting cannot fix it: each round stops after 1 attempt instead of
        # burning its 40s lock-wait budget — the in-flow round and the EXIT
        # re-entry each burn exactly one 30s attempt (the slow-fail stub
        # advances the fake clock 30s per try), then give up loudly.
        self.assertEqual(len(calls), 2, calls)
        self.assertIn("failed after 30s", proc.stderr)
        self.assertIn("did not succeed", proc.stderr)
        self.assertNotIn("repaired", proc.stdout)

    def test_clean_state_never_invokes_configure(self):
        proc = self._run_script()
        self.assertEqual(self._configure_calls(), [])
        self.assertNotIn("interrupted state", proc.stderr)
        self.assertNotIn("repaired", proc.stdout)

    def test_leftover_updates_journal_alone_triggers_repair(self):
        # Audit silent but an all-digit journal left under updates/ — the
        # same evidence apt's own "dpkg was interrupted" check keys on —
        # must enter repair; success consolidates the journal for real (the
        # stub cleans it in sync).
        (self.updates / "12345").write_text("journal\n")
        proc = self._run_script()
        calls = self._configure_calls()
        self.assertEqual(len(calls), 1, calls)
        self.assertIn("dpkg admin state repaired (configure attempt 1)", proc.stdout)

    def test_unrunnable_audit_falls_through_to_repair(self):
        (self.state / "audit-fail").write_text("1")
        proc = self._run_script()
        calls = self._configure_calls()
        self.assertEqual(len(calls), 1, calls)
        self.assertIn("dpkg admin state repaired (configure attempt 1)", proc.stdout)


class WorkflowWorkingDirectoryPolicyTests(unittest.TestCase):
    """Every `working-directory:` in the CI workflows names a path that exists.

    Round-37 shipped a `pinvoy3-app/...` filter entry (dead), and the r6
    fixwave shipped `working-directory: pinvoy3-app` in all five release
    build jobs at once — GitHub fails a step whose working-directory does
    not exist and none of those steps is continue-on-error, so every
    release leg died at 安装前端依赖 before producing artifacts. The r8
    sweep widened the pin from release-packages.yml to every CI workflow:
    the same first-segment typo class in pr-check.yml would kill PR legs
    the same way, and PR CI does not exercise the release workflow at all,
    so only an in-repo pin can hold the class dead. Top-level segments of
    the build-time paths (…/target/release/bundle/…) cannot be checked
    deeper than the checkout, so the pin asserts the first path segment of
    every working-directory exists in the repository — exactly the
    granularity this typo class has bitten at, twice.
    """

    WORKFLOW_FILES = tuple(
        sorted((ROOT / ".github/workflows").glob("*.yml"))
        + sorted((ROOT / ".github/workflows").glob("*.yaml"))
    )

    def test_workflow_working_directories_resolve_to_real_paths(self):
        for workflow in self.WORKFLOW_FILES:
            text = workflow.read_text(encoding="utf-8")
            for raw in re.findall(r"working-directory:[ \t]*([^\n#]+)", text):
                path = raw.strip().strip("\"'")
                first = path.split("/")[0]
                # A `./`-prefixed segment names the same directory as the
                # bare form; strip the prefix so the r6 typo class cannot
                # hide behind it (`./pinvou3-app` must resolve too).
                if first.startswith("./"):
                    first = first[2:] or "."
                self.assertTrue(
                    bool(first) and (ROOT / first).exists(),
                    f"{workflow.name}: working-directory names a path that does not exist: {path!r}",
                )


def _invocation_lines(path):
    """The shared lane scanner for the npm/pip bounds walkers: comment
    lines dropped first, backslash continuations joined, whitespace runs
    squeezed (see NpmCiBoundsPolicyTests._npm_ci_scan_text for the r14
    rationale; the pip walker adopted it in the r15 review)."""
    code = "\n".join(
        line
        for line in path.read_text(encoding="utf-8").splitlines()
        if not line.strip().startswith("#")
    )
    joined = re.sub(r"\\\n", " ", code)
    return [re.sub(r"[ \t]+", " ", line.strip()) for line in joined.splitlines()]


# The npm `ci` lane shape, shared by the walkers and the r16 probe pin.
# After `npm`, only dash-prefixed flag tokens may precede the `ci` token —
# so `npm run ci` never matches — but each flag's value is consumed in BOTH
# attachment forms: attached (`--prefix=x`) and space-separated
# (`--prefix <dir>`, the form of the seven live workflow/journey lanes).
# The r15 dash-flag-generic rewrite accepted only the attached form and
# silently dropped every space-form lane from walker coverage (r16-M1).
# The r18 wave closes the catastrophic-backtracking class CodeQL 739/740
# measured: unguarded, a token after a flag parsed BOTH as that flag's
# space-form value and as the next flag, so a failing line
# (`npm -! -! …` with no `ci`) made the engine enumerate a Fibonacci
# number of partitions, and one crafted line in any walked file wedged
# the walker. Three guards keep the partition unique without possessive
# quantifiers (`*+` requires Python 3.11+, while this suite also runs on
# Python 3.9):
#   * `(?!-)` keeps value tokens and flag tokens in disjoint classes —
#     a dash-prefixed token is always a flag, never a value — so the
#     flag/value partition ambiguity is gone at the language level. The
#     narrowed corner (a dash-prefixed space-form value that is not itself
#     a valid flag, e.g. `npm --prefix - ci`) is rejected by npm itself
#     and pinned below.
#   * `(?!ci\b)` keeps the ` ci` anchor token out of space-form values.
#   * `[^\s=-]` immediately after `--?` forbids `-` as the first character
#     of a flag body. Without it, `[^\s=]+` after `--?` can split `--a`
#     either as `-` + `-a` or `-` + `--a` / `a`, giving two equivalent
#     splits per flag token (2^N backtracking on `"npm " + "--a "*n` with
#     no `ci` tail, measured >3s at n=24). With dash ownership unique there
#     is exactly one partition per token, so plain `*` stays linear. A bare
#     ` --` end-of-options separator (e.g. `npm -- ci`) gets its own branch;
#     it requires a space right after `--`, disjoint from flag bodies, so
#     `npm -- ci` is still bounded without adding backtracking ambiguity.
_NPM_CI_LANE_RX = r"\bnpm(?: --| --?[^\s=-][^\s=]*(?:=\S+|\s+(?!-)(?!ci\b)\S+)?)* ci\b"
# The per-leg bound that must END the head before a matched lane:
# an inline GNU timeout with --kill-after, or the journey helper.
_LANE_HEAD_BOUND_RX = r"(?:timeout --kill-after=\d+ \d+|run_with_timeout \d+)\s*$"

# The pip `install` lane shape, shared by the pip walker and its probe pin.
# Accepts both interpreter spellings (`python3 -m pip` and `python -m pip` —
# the bare spelling was a latent evasion) and both module spellings
# (`pip install` / `-mpip install`); `pip list`-style non-install uses stay
# unmatched. The bound must END the head, so a decoy invocation followed by
# `true && pip …` cannot satisfy the anchor.
_PIP_INSTALL_LANE_RX = r"(?:python3? (?:-m ?)?)?(?:mpip3?|pip3?) install\b"


# The bounds walkers' shared file discovery (the npm ci, pip install and
# curl walkers below all walk this exact list). Workflows plus the
# operational shell lanes, extended (r17 review) with the script-source
# extensions a lane could otherwise hide behind: scripts/**/*.py, *.ps1
# (e.g. build-windows-ota.ps1) and *.mjs were all outside the original
# *.sh-only walks. scripts/tests/ stays excluded — the policy tests' own
# probe strings are not lanes, and walking them would make every walker
# false-red on its own pin.
_BOUNDS_SCRIPT_SOURCE_GLOBS = ("*.py", "*.ps1", "*.mjs")


def _bounds_walker_paths(root=ROOT):
    """Every file the timeout/bounds walkers must scan, deterministic order."""
    workflow_paths = sorted((root / ".github/workflows").glob("*.yml")) + sorted(
        (root / ".github/workflows").glob("*.yaml")
    )
    shell_paths = (
        sorted((root / "scripts").glob("*.sh"))
        + sorted((root / "scripts/ci").glob("*.sh"))
        + sorted((root / "scripts/asr").glob("*"))
        + sorted((root / "pinvou3-app/scripts").glob("*.sh"))
    )
    source_paths = sorted(
        path
        for extension in _BOUNDS_SCRIPT_SOURCE_GLOBS
        for path in (root / "scripts").rglob(extension)
        if (root / "scripts" / "tests") not in path.parents
    )
    return workflow_paths + shell_paths + source_paths


# The curl lane shape, shared by the curl walker and its probe pin. `curl`
# must be followed by an argument-shaped token (dash flag, quoted string,
# shell variable, or URL): requirement lists (`for command_name in curl
# tar`), install lines ending in a bare `curl`, and quoted prose stay
# unmatched, while command-prefix shapes (`sudo curl`, `xargs curl`) still
# match because the token AFTER curl decides, not the token before it.
_CURL_LANE_RX = r"\bcurl\s+(?=[\"'$-]|https?://)"
# The per-transfer bounds every curl lane must carry, in either attachment
# form (`--flag <n>` — the shape of all live lanes — or `--flag=<n>`), any
# order relative to each other. Literal seconds only, like the npm/pip
# head bounds: a variable-shaped value fails closed and must extend the pin.
_CURL_CONNECT_TIMEOUT_RX = r"--connect-timeout(?:=|\s)\d+\b"
_CURL_MAX_TIME_RX = r"--max-time(?:=|\s)\d+\b"


def _curl_lane_violation(line):
    """Violation message for one comment-stripped, continuation-joined lane
    line, or None when the line is not a curl lane or carries both
    per-transfer bounds (a wedged-registry-grade hang in one curl cannot
    ship while this returns None)."""
    if not re.search(_CURL_LANE_RX, line):
        return None
    missing = [
        name
        for name, bound_rx in (
            ("--connect-timeout <n>", _CURL_CONNECT_TIMEOUT_RX),
            ("--max-time <n>", _CURL_MAX_TIME_RX),
        )
        if not re.search(bound_rx, line)
    ]
    if not missing:
        return None
    return "curl lane missing " + " and ".join(missing) + ": " + repr(line)


class NpmCiBoundsPolicyTests(unittest.TestCase):
    """Every npm ci lane in CI and the journey script carries a per-leg timeout bound.

    The r4 wave bounded the journey and frontend-test lanes and the r6 wave
    closed the last two stragglers (relay-test, release-contract-test); a
    lane regressing to a bare `npm ci` re-opens the exact wedged-registry
    hang this policy exists for ("fails the leg, not the job window").

    Behavioral arm (review P2 @7eaa9415a): on hosts without a GNU timeout
    the degrade branch must still enforce the invocation's own budget
    through the perl polling deadline (fork on POSIX/MSYS, the documented system(1, LIST) spawn on native Win32 perl) — exercised with a fake npm child that outlives
    the budget, via a PATH shim that fails the `timeout --version` probe so
    the branch is reached deterministically on every host.
    """

    def test_npm_ci_bounded_degrade_branch_deadlines_a_stalled_child(self):
        if shutil.which("perl") is None:
            self.skipTest("perl is unavailable on this host; the deadline arm cannot run")
        tmp = tempfile.mkdtemp(prefix="npm-ci-bounded-degrade-")
        self.addCleanup(shutil.rmtree, tmp, ignore_errors=True)
        shim = os.path.join(tmp, "bin")
        os.mkdir(shim)
        # A `timeout` shim whose --version probe fails sends the helper down
        # the degrade branch on every host; the fake npm child sleeps well
        # past the 1-second budget.
        timeout_shim = os.path.join(shim, "timeout")
        with open(timeout_shim, "w", encoding="utf-8") as handle:
            handle.write("#!/usr/bin/env bash\nexit 1\n")
        os.chmod(timeout_shim, 0o755)
        npm_shim = os.path.join(shim, "npm")
        grandchild_pid_path = os.path.join(tmp, "grandchild.pid")
        with open(npm_shim, "w", encoding="utf-8") as handle:
            handle.write(
                "#!/usr/bin/env bash\n"
                "( sleep 30 ) &\n"
                f"echo $! > '{grandchild_pid_path}'\n"
                "sleep 5\n"
                "exit 0\n"
            )
        os.chmod(npm_shim, 0o755)
        env = dict(os.environ)
        env["PATH"] = shim + os.pathsep + env.get("PATH", "")
        env.pop("NPM_FETCH_TIMEOUT_MS", None)
        env.pop("NPM_FETCH_RETRIES", None)
        # The killed bash's orphaned `sleep` grandchild inherits any stdout/
        # stderr pipes and would keep subprocess.run's readers blocked until
        # IT exits — drain timing must measure the deadline, not the pipe.
        # Redirect both streams to a file instead.
        out_path = os.path.join(tmp, "out.log")
        # On a heavily loaded host perl/bash startup can occasionally eat the
        # whole 1s budget before fake npm writes grandchild.pid; retry only
        # that never-spawned setup case (the orphan assertion still runs in
        # full whenever the grandchild existed).
        for _attempt in range(3):
            if os.path.exists(grandchild_pid_path):
                os.unlink(grandchild_pid_path)
            started = time.monotonic()
            with open(out_path, "w", encoding="utf-8") as out:
                completed = subprocess.run(
                    ["bash", str(ROOT / "scripts/ci/npm-ci-bounded.sh"), "1"],
                    stdout=out,
                    stderr=out,
                    env=env,
                    timeout=60,
                )
            elapsed = time.monotonic() - started
            if os.path.exists(grandchild_pid_path):
                break
        with open(out_path, "r", encoding="utf-8") as handle:
            output_text = handle.read()
        self.assertNotEqual(
            completed.returncode,
            0,
            "a child outliving the budget must be killed, not returned success "
            f"(rc={completed.returncode}, output tail={output_text[-200:]!r})",
        )
        self.assertLess(
            elapsed,
            4.0,
            f"the polling deadline must fire at the 1s budget; the helper ran {elapsed:.2f}s",
        )
        self.assertIn(
            "perl polling deadline",
            output_text,
            "the degrade branch must announce the deadline it actually applies",
        )
        # Review P2 @61f8bdd80: the deadline kill must cover the whole tree.
        # The fake npm spawned a 30s grandchild before stalling; after the
        # wrapper reports 124, that grandchild must be gone too — a
        # direct-child-only kill would leave it installing for another ~29s
        # while the caller already failed the step. Poll briefly for the
        # SIGKILL propagation, then hard-assert.
        with open(grandchild_pid_path, encoding="utf-8") as handle:
            grandchild_pid = int(handle.read().strip())

        def grandchild_completed():
            # Non-destructive completion check. Native Windows Python's
            # os.kill(pid, 0) is not observational: any non-CTRL signal goes
            # through TerminateProcess, so the test would supply the cleanup
            # it is meant to verify. Probe in the pid namespace that recorded
            # the pid (the fake npm is a bash child, so $! is an MSYS pid) via
            # bash's signal-0 `kill`, which only tests existence and never
            # delivers a terminating signal; POSIX hosts use os.kill(pid, 0),
            # which is observational there.
            if os.name == "nt":
                probe = subprocess.run(
                    ["bash", "-c", f"kill -0 {grandchild_pid} 2>/dev/null"],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                )
                return probe.returncode != 0
            try:
                os.kill(grandchild_pid, 0)
            except ProcessLookupError:
                return True
            except PermissionError:
                return False
            return False

        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if grandchild_completed():
                break
            time.sleep(0.1)
        self.assertTrue(
            grandchild_completed(),
            f"the deadline kill must terminate npm's process tree, not just the direct child "
            f"(grandchild {grandchild_pid} outlived the deadline report)",
        )

    # The r8 wave added the guarded-helper shape for the non-Linux lanes
    # (scripts/ci/npm-ci-bounded.sh): the macOS images ship no GNU timeout and
    # the Windows pwsh lanes resolve `timeout` to System32's sleep utility, so
    # a bare `timeout` prefix there failed the leg (exit 127 / "Invalid
    # syntax") before npm even started. Those lanes call the helper under
    # `bash`, so they carry no in-file `npm ci` line for the lane pin below to
    # see — test_non_linux_npm_ci_legs_use_the_guarded_helper pins them
    # explicitly instead.

    # Enumerated from the workflows at pin time; a NEW workflow file with an
    # npm ci lane is picked up automatically by the all-workflows pin below,
    # and its non-Linux jobs must call the helper to satisfy this class.
    BOUNDED_FILES = (
        ROOT / ".github/workflows/pr-check.yml",
        ROOT / ".github/workflows/release-packages.yml",
        ROOT / "scripts/run-user-journey-tests.sh",
    )

    # (file, exact count of helper invocations, the jobs the calls belong to)
    HELPER_SITES = (
        (ROOT / ".github/workflows/pr-check.yml", 2,
         "macos-rust-check universal-bundle smoke + windows-codex-runtime-test"),
        (ROOT / ".github/workflows/release-packages.yml", 2,
         "build-windows-x64 + build-macos-universal"),
    )

    def test_every_npm_ci_lane_is_timeout_bounded(self):
        # `run:` blocks carry the bound inline on the invocation line; the
        # journey script carries it via run_with_timeout on the same line.
        # Comment lines are skipped so prose mentioning npm ci cannot
        # satisfy (or trip) the pin. The --prefix form is matched by the
        # same regex — an earlier draft keyed on the literal substring
        # "npm ci", which `npm --prefix X ci` does not contain, and the
        # mutation probe against a stripped prefix lane stayed green.
        # The r8 wave tightened the bound check from a bare "timeout"
        # substring (a trailing `# add timeout later` comment could satisfy
        # it while the lane stayed unbounded) to requiring an actual timeout
        # invocation between the line head and the npm token.
        for path in self.BOUNDED_FILES:
            self._assert_lanes_bounded(path)

    def test_every_workflow_npm_ci_lane_is_covered(self):
        # The lane pin above enumerates a fixed file list, so a brand-new
        # workflow file could grow an unbounded npm ci lane invisibly.
        # This pin walks every workflow file in the repo with the same
        # assertion, so new files are covered the moment they appear.
        # The walk is *.yml + *.yaml — the same both-extension shape the
        # working-directory and pip walkers use, so a future .yaml workflow
        # cannot slip past just this walker (r11 review minor).
        workflows = sorted(
            list((ROOT / ".github/workflows").glob("*.yml"))
            + list((ROOT / ".github/workflows").glob("*.yaml"))
        )
        self.assertTrue(workflows, "no workflow files found")
        for path in workflows:
            self._assert_lanes_bounded(path)

    def _npm_ci_scan_text(self, path):
        # Comment lines are dropped FIRST (a `# note \` comment must not
        # swallow the next code line), backslash continuations are joined
        # (a `timeout … npm \` + newline + `ci …` wrap is one invocation —
        # the r14 review found the unjoined line-based matcher let a pure
        # reflow disarm the policy), and whitespace runs are squeezed so an
        # indent-shifted `npm   ci` cannot dodge the token match either.
        # Shared with the pip walker since the r15 review (its unjoined
        # scanner false-red on the same reflow class).
        return _invocation_lines(path)

    def _assert_lanes_bounded(self, path):
        for stripped in self._npm_ci_scan_text(path):
            npm_match = re.search(_NPM_CI_LANE_RX, stripped)
            if not npm_match:
                continue
            head = stripped[:npm_match.start()]
            self.assertRegex(
                head,
                _LANE_HEAD_BOUND_RX,
                f"{path.name}: npm ci lane without a timeout bound before the invocation: {stripped!r}",
            )

    def test_shell_script_npm_ci_lanes_are_bounded(self):
        # The r14 review found the last two unbounded npm ci lanes in the
        # maintainer release scripts (release-deb.sh / release-macos.sh).
        # This walker covers every file in the shared bounds-walker
        # discovery — workflows, the operational scripts under scripts/,
        # scripts/ci/, scripts/asr/ and pinvou3-app/scripts/, and (r17
        # review) the script-source extensions scripts/**/*.py, *.ps1 and
        # *.mjs a lane could otherwise hide behind — so a future lane
        # cannot regress invisibly.
        # Two per-file exclusions, each with its own dedicated pin:
        # npm-ci-bounded.sh IS the bound mechanism (its unbounded tail is
        # the documented loud degrade to the job cap);
        # prepare-codex-bridge-runtime.sh invokes npm indirectly through an
        # args array pinned by test_bridge_prep_npm_ci_lanes_are_bounded,
        # and its prose WARNING line names "npm ci" without being a lane —
        # walking it here false-reds on that echo, so the bridge-prep test
        # stays the npm pin for that file (its curl lane is still walked by
        # CurlBoundsPolicyTests).
        excluded_names = ("npm-ci-bounded.sh", "prepare-codex-bridge-runtime.sh")
        script_files = [
            p for p in _bounds_walker_paths() if p.name not in excluded_names
        ]
        self.assertGreaterEqual(len(script_files), 20, "scripts walk lost its coverage")
        for path in script_files:
            self._assert_lanes_bounded(path)

    def test_npm_lane_matcher_holds_space_form_flag_values(self):
        # r16-M1 regression pin: the r15 dash-flag-generic rewrite of the
        # lane matcher consumed only attached flag values (`--prefix=x`)
        # and silently dropped all seven live space-form lanes
        # (`npm --prefix <dir> ci` — pr-check.yml 753/861/895/1469/1477 and
        # the journey script's two lanes) from walker coverage, so a
        # bound-strip on any of them shipped this whole suite green. The
        # matcher must accept the flag value in both attachment forms and
        # still demand the bound at the head end in every matched shape,
        # while `npm run ci` (and a flag-valued `run`) stays unmatched.
        def lane(line, message):
            match = re.search(_NPM_CI_LANE_RX, line)
            self.assertIsNotNone(match, f"{message}: lane not matched: {line!r}")
            self.assertRegex(
                line[: match.start()],
                _LANE_HEAD_BOUND_RX,
                f"{message}: bound not required at the head end: {line!r}",
            )

        # The shipped space-form shapes (the exact r16-M1 escape class):
        lane("timeout --kill-after=15 600 npm --prefix pinvou3-app ci", "workflow space-form")
        lane(
            "timeout --kill-after=15 300 npm --prefix ../remote-control-relay ci"
            " --prefer-offline --no-audit",
            "workflow space-form with post-ci flags",
        )
        lane("run_required run_with_timeout 1800 npm --prefix pinvou3-app ci", "journey space-form")
        # Attached-value and plain forms keep matching:
        lane("timeout --kill-after=15 600 npm --prefix=x ci", "attached value form")
        lane("timeout --kill-after=15 600 npm ci --prefer-offline --no-audit", "plain form")
        # Unbounded variants must FAIL the head check (a stripped bound is red):
        for stripped_line in (
            "npm --prefix pinvou3-app ci",
            "npm --prefix=x ci",
            "npm ci --prefer-offline",
            # A bare `timeout` without --kill-after is not an accepted bound.
            "timeout 600 npm --prefix pinvou3-app ci",
        ):
            match = re.search(_NPM_CI_LANE_RX, stripped_line)
            self.assertIsNotNone(match, f"decoy lane not matched: {stripped_line!r}")
            with self.assertRaises(AssertionError):
                self.assertRegex(stripped_line[: match.start()], _LANE_HEAD_BOUND_RX)
        # Not lanes: the flag group only consumes dash-prefixed tokens.
        self.assertIsNone(re.search(_NPM_CI_LANE_RX, "npm run ci"))
        self.assertIsNone(re.search(_NPM_CI_LANE_RX, "npm --prefix pinvou3-app run ci"))
        # The `(?!-)` value guard pins the r18 matcher: a dash-prefixed
        # token in the space-form value slot parses as a flag instead, and
        # a lone-dash value (`npm --prefix - ci` — rejected by npm itself)
        # is not a lane at all, while a real dash-prefixed flag after a
        # flag keeps matching.
        self.assertIsNone(re.search(_NPM_CI_LANE_RX, "npm --prefix - ci"))
        lane(
            "timeout --kill-after=15 600 npm --prefix pinvou3-app --no-audit ci",
            "flag after a space-form value",
        )
        # A flag directly before `ci` must match: this is the shape a
        # dropped `(?!ci\b)` value guard
        # breaks (the committed value would swallow the ` ci` anchor).
        lane("timeout --kill-after=15 600 npm --no-audit ci", "flag directly before ci")

    def test_npm_lane_matcher_stays_linear_on_flag_token_runs(self):
        # CodeQL 739/740 pin: the unguarded matcher parsed a dash-prefixed
        # token after a flag BOTH as the flag's space-form value and as the
        # next flag, so a failing line (`npm -! -! …` with no `ci`) made the
        # backtracking engine enumerate a Fibonacci number of partitions —
        # 28 tokens already cost 60ms, doubling per +2 tokens, and one such
        # line in any walked file would wedge the walker. The `(?!-)` value
        # guard plus `[^\s=-]` after `--?` give each flag token a single
        # parse, so plain `*` stays linear without a Python 3.11+ possessive
        # quantifier. At this size the unguarded matcher cannot finish
        # before the job cap, so completing with these verdicts is the
        # regression signal for a dropped guard — no wall-clock assertion
        # needed. (The `--a` double-dash ambiguity is pinned under a
        # subprocess timeout in the test below.)
        unbounded = "npm" + " -!" * 20000
        self.assertIsNone(re.search(_NPM_CI_LANE_RX, unbounded))
        bounded = "timeout --kill-after=15 600 " + "npm" + " -!" * 20000 + " ci"
        match = re.search(_NPM_CI_LANE_RX, bounded)
        self.assertIsNotNone(match, "bounded flag-token run lane not matched")
        self.assertRegex(
            bounded[: match.start()],
            _LANE_HEAD_BOUND_RX,
            "bound not required at the head end of the flag-token run",
        )

    def test_npm_lane_matcher_valid_flag_table(self):
        # Real lane shapes enumerated from the repo workflows/scripts plus
        # flag attachment permutations and negative lookalikes. Note `ci\b`
        # is a word boundary, so `ci-extra` still anchors on `ci` (the `-`
        # boundary matches); non-word-boundary suffixes like `cicd` do not.
        true_lanes = [
            "npm ci",
            "npm --prefix pinvou3-app ci",
            "npm --prefix remote-control-relay ci",
            "npm --prefix ../remote-control-relay ci",
            "npm --prefix=x ci",
            "npm --registry https://example.test ci",
            "npm --cache=/tmp/c ci",
            "npm --no-audit ci",
            "npm --no-audit --registry https://example.test --cache=/tmp/c ci",
            "npm -g --prefix=/opt/npm ci",
            "npm --registry https://example.test --no-audit ci",
            "npm --registry ci",
            "npm -- ci",
            "npm --no-audit -- ci",
            "npm -- ci --dry-run",
        ]
        false_lanes = [
            "npm run ci",
            "npm install ci",
            "npm --prefix pinvou3-app run ci",
            "npm --prefix - ci",
            "npm --registry https://example.test install",
            "npm --no-audit cicd",
            "npm ci2",
            "npm -- ci2",
            "npm --registry=ci install",
            "npm --flag -a",
        ]
        for line in true_lanes:
            with self.subTest(line=line):
                match = re.search(_NPM_CI_LANE_RX, line)
                self.assertIsNotNone(match, f"valid lane not matched: {line!r}")
                bounded_line = "timeout --kill-after=15 600 " + line
                bounded_match = re.search(_NPM_CI_LANE_RX, bounded_line)
                self.assertIsNotNone(bounded_match)
                self.assertRegex(
                    bounded_line[: bounded_match.start()], _LANE_HEAD_BOUND_RX
                )
        for line in false_lanes:
            with self.subTest(line=line):
                self.assertIsNone(
                    re.search(_NPM_CI_LANE_RX, line),
                    f"non-lane matched: {line!r}",
                )
        # `ci\b` boundary semantics pinned explicitly so future edits to
        # the lookahead must make a deliberate choice here.
        self.assertIsNotNone(re.search(_NPM_CI_LANE_RX, "npm --flag ci-extra"))

    def test_npm_lane_matcher_redos_double_dash_runs_stay_linear(self):
        # `"npm " + "--a "*n` (no `ci`) has 2^N dash-ownership partitions
        # if `[^\s=]+` may eat the second dash; at n=28 an exponential
        # matcher runs for minutes while the linear matcher finishes in
        # microseconds. Run each interpreter in a fresh subprocess with a
        # 3s timeout so an exponential regression reliably times out,
        # and verify Python 3.9 `re.compile` compatibility (no `*+`).
        script = (
            "import json, re, sys, time\n"
            "rx = re.compile(sys.argv[1])\n"
            "times = {}\n"
            "for label, seq in (('flag', '--a '), ('bare', '-- ')):\n"
            "    for n in (10, 20, 28, 40):\n"
            "        line = 'npm ' + seq * n\n"
            "        start = time.perf_counter()\n"
            "        found = rx.search(line)\n"
            "        times[label + ':' + str(n)] = (time.perf_counter() - start) * 1000\n"
            "        if found is not None:\n"
            "            raise SystemExit('unexpected lane match without ci tail: ' + label)\n"
            "    if rx.search('npm ' + seq * 40 + 'ci') is None:\n"
            "        raise SystemExit('expected lane match with ci tail: ' + label)\n"
            "print(json.dumps(times))\n"
        )
        interpreters = []
        for candidate in (
            sys.executable,
            "/usr/bin/python3",
            "/opt/homebrew/bin/python3",
        ):
            resolved = os.path.realpath(candidate)
            if resolved not in interpreters and os.path.isfile(candidate):
                interpreters.append(resolved)
        self.assertTrue(interpreters, "no Python interpreter found for ReDoS probe")
        for interpreter in interpreters:
            try:
                completed = subprocess.run(
                    [interpreter, "-c", script, _NPM_CI_LANE_RX],
                    capture_output=True,
                    text=True,
                    timeout=3,
                )
            except subprocess.TimeoutExpired:
                self.fail(
                    f"{interpreter}: _NPM_CI_LANE_RX exceeded 3s on "
                    "'npm ' + '--a '*28 without ci (exponential backtracking)"
                )
            self.assertEqual(
                completed.returncode, 0,
                f"{interpreter}: probe failed: {completed.stderr}",
            )
            timings = json.loads(completed.stdout.strip())
            for ms in timings.values():
                self.assertLess(
                    ms, 100.0, f"{interpreter}: regex search took {ms:.3f}ms"
                )

    def test_release_script_npm_ci_lanes_use_the_guarded_helper(self):
        # The release scripts run on maintainer machines, including macOS
        # hosts where a bare `timeout` prefix is the exact exit-127 shape
        # the r8 wave fixed for the CI lanes — so the lanes must go through
        # the helper, not an inline timeout. The helper call leaves no
        # `npm ci` token for the lane walker, so pin the call count here
        # (dropping the helper or falling back to a bare timeout reds).
        for name in ("release-deb.sh", "release-macos.sh"):
            path = ROOT / "scripts" / name
            code = "\n".join(self._npm_ci_scan_text(path))
            count = code.count("npm-ci-bounded.sh")
            self.assertEqual(
                count, 1,
                f"{name}: expected exactly 1 npm-ci-bounded.sh call, found {count}",
            )
            self.assertNotIn(
                "npm ci", code,
                f"{name}: npm ci must run through the bounded helper, not a raw invocation",
            )

    def test_non_linux_npm_ci_legs_use_the_guarded_helper(self):
        # The four non-Linux npm ci legs carry no `npm ci` line (they call
        # the helper), so the lane pins cannot see them. Pin the exact
        # helper-invocation count per file instead: dropping a call (falling
        # back to a bare `timeout`, which is what exited 127 / "Invalid
        # syntax" on macOS and pwsh) or deleting the helper handoff turns
        # this red. The count runs over comment-stripped lines (r12 review):
        # a raw substring count let a prose comment naming the helper red the
        # gate, and let a call line turned into a comment keep the count
        # green with an unbounded leg.
        for path, expected, jobs in self.HELPER_SITES:
            code_lines = [
                line
                for line in path.read_text(encoding="utf-8").splitlines()
                if not line.strip().startswith("#")
            ]
            count = "\n".join(code_lines).count("npm-ci-bounded.sh")
            self.assertEqual(
                count, expected,
                f"{path.name}: expected {expected} npm-ci-bounded.sh call(s) ({jobs}), found {count}",
            )
        self.assertTrue(
            (ROOT / "scripts/ci/npm-ci-bounded.sh").exists(),
            "scripts/ci/npm-ci-bounded.sh is missing — the non-Linux npm ci legs call it",
        )
        # The helper's guard must probe GNU-ness, not mere existence (r12
        # review): on Windows images System32's `timeout.exe` resolves on
        # PATH ahead of Git's coreutils and rejects `--version`, so an
        # existence-only probe could silently become the exact "Invalid
        # syntax" failure the helper exists to prevent if the image PATH
        # order changes.
        helper_text = (ROOT / "scripts/ci/npm-ci-bounded.sh").read_text(encoding="utf-8")
        self.assertIn(
            "timeout --version >/dev/null 2>&1",
            helper_text,
            "npm-ci-bounded.sh must probe GNU-ness with `timeout --version`, not just command -v existence",
        )

    def test_bridge_prep_npm_ci_lanes_are_bounded(self):
        # The bridge-prep lanes run `npm ci` from inside scripts the
        # workflow-level pins cannot see (r12 review): the macOS runtime-test
        # job calls prepare-codex-bridge-runtime.sh directly, and the release
        # deb/macos/windows legs reach codex-bridge.js's spawnSync npm ci via
        # build.js. Both now carry the same per-leg budget discipline as the
        # workflow lanes; a regression to an unbounded npm ci in either file
        # turns this red (the header contract in npm-ci-bounded.sh — "every
        # npm ci lane in CI carries a per-leg bound" — covers these lanes
        # too).
        prepare = (ROOT / "pinvou3-app/scripts/prepare-codex-bridge-runtime.sh")
        prepare_text = prepare.read_text(encoding="utf-8")
        self.assertIn(
            'timeout --kill-after=15 "$NPM_CI_BUDGET_SECS"',
            prepare_text,
            "bridge-prep npm ci must run under the bounded runner",
        )
        self.assertIn(
            "timeout --version >/dev/null 2>&1",
            prepare_text,
            "the bridge-prep bound must probe GNU-ness, not mere existence",
        )
        self.assertIn(
            "--connect-timeout 15 --max-time 600",
            prepare_text,
            "the Node runtime tarball download must carry a whole-transfer cap",
        )
        bridge = (ROOT / "pinvou3-app/scripts/tauri/codex-bridge.js")
        bridge_text = bridge.read_text(encoding="utf-8")
        self.assertIn(
            "timeout: npmCiBudgetSecs * 1000",
            bridge_text,
            "the Windows bridge-prep spawnSync npm ci must carry a timeout",
        )
        self.assertIn(
            'killSignal: "SIGKILL"',
            bridge_text,
            "the bounded npm ci must hard-kill on expiry (npm spawns children)",
        )
        self.assertIn(
            "throw new Error(`${label}失败：${result.error.message ?? result.error}`)",
            bridge_text,
            "checkedSpawn must re-label spawn errors — a budget expiry surfaces as a bare ETIMEDOUT with a null exit code, never reaching the labeled status branch (r13 review)",
        )

    def test_npm_ci_lanes_carry_a_portable_fetch_bound(self):
        # The `timeout` prefix only exists where GNU coreutils is on PATH; on
        # the macOS images and the Windows lanes every helper degrades to a
        # bare `npm ci`, so the per-leg total bound silently disappears and a
        # wedged registry burns the whole job window — the exact failure this
        # discipline exists to prevent. npm's own --fetch-timeout /
        # --fetch-retries bound that hang class portably, so every npm ci lane
        # must carry them. Full-line comments are stripped first: moving a flag
        # into a full-line comment must not keep this green with an unbounded
        # lane. Every site is pinned per LANE, not by whole-file presence: the
        # bridge-prep sites used to satisfy a whole-file grep from a dead
        # function or an unused variable while the actual lane ran unflagged
        # (round-2 review mutations), so the assertions below target the
        # invocation lines themselves. An unused variable, a full-line
        # comment, an inline trailing comment, or a ${VAR:+…} conditional on
        # a pinned lane cannot satisfy the gate while the lane runs unflagged.
        # Known textual limit (documented, accepted): a conditional that still
        # calls npmFetchFlags() on the lane path keeps the bound and passes —
        # these are text pins, not a shell/js interpreter. Backslash
        # continuations are joined first (the helper's exec lanes legitimately
        # carry the flags on a continuation line), then full-line comment
        # logical lines are dropped.
        def _logical_code_lines(path, marker):
            logical = []
            buffer = None
            for line in path.read_text(encoding="utf-8").splitlines():
                if buffer is not None:
                    line = buffer + line.lstrip()
                    buffer = None
                stripped = line.rstrip()
                if stripped.endswith("\\"):
                    buffer = stripped[:-1]
                    continue
                if line.lstrip().startswith(marker):
                    continue
                logical.append(line)
            if buffer is not None:
                logical.append(buffer)
            return logical

        def _shell_code_portion(line):
            # Cut an inline trailing shell comment so flag-shaped text in it
            # cannot satisfy the shape assertion (these lane lines carry no
            # quoted '#', so a naive cut is exact here).
            return line.split(" #")[0]

        def _assert_unconditional(code, line):
            # A ${VAR:+…} conditional expansion can suppress the flags at
            # runtime while the literal flag text stays on the line, so the
            # pinned lanes must apply the bound unconditionally.
            self.assertNotIn(
                ":+",
                code,
                "fetch-bound lanes must apply the bound unconditionally — a "
                f"${{VAR:+…}} conditional can suppress it invisibly: {line!r}",
            )

        helper = "\n".join(
            _logical_code_lines(ROOT / "scripts/ci/npm-ci-bounded.sh", "#")
        )
        # Both branches of the helper: the bounded one and the degrade one.
        exec_lines = [
            line for line in helper.splitlines() if line.lstrip().startswith("exec ")
        ]
        self.assertEqual(
            len(exec_lines),
            3,
            "npm-ci-bounded.sh must keep exactly its three exec lanes (the "
            "timeout branch, the perl polling-deadline branch, and the "
            "perl-missing degrade branch); extend this pin when a branch is "
            "added",
        )
        for line in exec_lines:
            code = _shell_code_portion(line)
            _assert_unconditional(code, line)
            self.assertIn(
                "--fetch-timeout=",
                code,
                "npm-ci-bounded.sh must apply --fetch-timeout on BOTH exec "
                f"lanes (the degrade branch is the unbounded one): {line!r}",
            )
            self.assertIn(
                "--fetch-retries=",
                code,
                f"npm-ci-bounded.sh must apply --fetch-retries on BOTH exec "
                f"lanes: {line!r}",
            )

        prepare = "\n".join(
            _logical_code_lines(
                ROOT / "pinvou3-app/scripts/prepare-codex-bridge-runtime.sh", "#"
            )
        )
        prepare_lines = prepare.splitlines()
        # The flags must be standalone npm_args array elements on their own
        # logical lines — whole-file presence let an unused variable keep a
        # green test while npm_args ran unflagged (round-2 review mutation).
        timeout_flag_lines = [
            line for line in prepare_lines if '"--fetch-timeout=' in line
        ]
        retries_flag_lines = [
            line for line in prepare_lines if '"--fetch-retries=' in line
        ]
        self.assertEqual(
            len(timeout_flag_lines),
            1,
            "prepare-codex-bridge-runtime.sh must carry --fetch-timeout as a "
            f"standalone npm_args element exactly once: {timeout_flag_lines!r}",
        )
        self.assertEqual(
            len(retries_flag_lines),
            1,
            "prepare-codex-bridge-runtime.sh must carry --fetch-retries as a "
            f"standalone npm_args element exactly once: {retries_flag_lines!r}",
        )
        # Both branches (the timeout branch and the degrade one) must consume
        # the flagged array: exactly one array definition, exactly two npm
        # invocations, each carrying the array — and no bare `npm ci` lane
        # outside it (the ::warning:: echo legitimately names "npm ci").
        self.assertEqual(
            len([line for line in prepare_lines if "npm_args=(" in line]),
            1,
            "prepare-codex-bridge-runtime.sh must keep exactly one npm_args "
            "array definition; extend this pin when a lane is added",
        )
        npm_invocations = [
            line
            for line in prepare_lines
            if "NPM_NODE_ROOT/bin/npm" in line
        ]
        self.assertEqual(
            len(npm_invocations),
            3,
            "prepare-codex-bridge-runtime.sh must keep exactly its three npm "
            "invocations (timeout branch + perl polling-deadline branch + "
            f"perl-missing degrade branch): {npm_invocations!r}",
        )
        for line in npm_invocations:
            self.assertIn(
                '"${npm_args[@]}"',
                line,
                "prepare-codex-bridge-runtime.sh must invoke npm through the "
                f"flagged npm_args array on both branches: {line!r}",
            )
        bare_ci = [
            line
            for line in prepare_lines
            if re.search(r"\bnpm\s+ci\b", line) and "::warning::" not in line
        ]
        self.assertFalse(
            bare_ci,
            "prepare-codex-bridge-runtime.sh must not add bare `npm ci` lanes "
            f"outside the flagged npm_args array: {bare_ci!r}",
        )

        bridge_lines = _logical_code_lines(
            ROOT / "pinvou3-app/scripts/tauri/codex-bridge.js", "//"
        )

        def _js_code_portion(line):
            # Cut an inline trailing // comment on the asserted lines (these
            # lines carry no `//` inside strings, so a naive cut is exact).
            return line.split("//")[0]

        # The spawn must construct its npmArgs THROUGH npmFetchFlags() — a
        # spawn stripped of the spread while a dead function keeps the flag
        # literals stayed green under the old whole-file grep (round-2 review
        # mutation) — and the flag literals must exist only on
        # npmFetchFlags()'s return line, so stashing them in an unused
        # variable or a second definition fails instead.
        npm_args_lines = [
            line for line in bridge_lines if "npmArgs:" in _js_code_portion(line)
        ]
        self.assertEqual(
            len(npm_args_lines),
            1,
            "codex-bridge.js must keep exactly one npmArgs spawn construction; "
            "extend this pin when a lane is added",
        )
        self.assertIn(
            "...npmFetchFlags()",
            _js_code_portion(npm_args_lines[0]),
            "the spawnSync npm ci lane must spread npmFetchFlags() into its "
            "npmArgs — the spawn itself must be pinned, not the whole file: "
            f"{npm_args_lines[0]!r}",
        )
        flag_literal_lines = [
            line
            for line in bridge_lines
            if "--fetch-timeout=" in _js_code_portion(line)
        ]
        self.assertEqual(
            len(flag_literal_lines),
            1,
            "the --fetch-timeout literal must exist only on npmFetchFlags()'s "
            "return line (a stash in an unused variable or a second "
            f"definition must fail here): {flag_literal_lines!r}",
        )
        self.assertIn(
            "--fetch-retries=",
            _js_code_portion(flag_literal_lines[0]),
            "npmFetchFlags() must return both portable fetch bounds on the "
            f"same return line: {flag_literal_lines[0]!r}",
        )

        # The journey lanes ride run_with_timeout, whose degrade branch is the
        # same unbounded bare exec on hosts without GNU timeout — the same
        # class this test exists to close, one helper over from
        # npm-ci-bounded.sh.
        journey = "\n".join(
            _logical_code_lines(ROOT / "scripts/run-user-journey-tests.sh", "#")
        )
        journey_ci_lines = [
            line for line in journey.splitlines() if re.search(r"\bci\b", line)
        ]
        self.assertEqual(
            len(journey_ci_lines),
            2,
            "run-user-journey-tests.sh must keep exactly its two npm ci lanes "
            "(pinvou3-app and remote-control-relay); extend this pin when a "
            "lane is added",
        )
        for line in journey_ci_lines:
            code = _shell_code_portion(line)
            _assert_unconditional(code, line)
            self.assertIn(
                "--fetch-timeout=",
                code,
                "run-user-journey-tests.sh npm ci lanes must carry the "
                f"portable fetch bound (run_with_timeout degrades without a "
                f"total per-leg bound without GNU timeout): {line!r}",
            )
            self.assertIn(
                "--fetch-retries=",
                code,
                "run-user-journey-tests.sh npm ci lanes must carry the "
                f"portable fetch-retries bound: {line!r}",
            )

    def test_journey_timeout_helper_body_is_bounded(self):
        # The lane pins above only see `run_with_timeout <secs>` at the CALL
        # sites; the bound itself lives in the helper body (r13 review). A
        # body stripped down to a bare `"$@"` kept every lane pin green while
        # every journey npm/pip lane ran unbounded — the exact gap the r12
        # review closed for the bridge-prep lanes — and an existence-only
        # `command -v` probe let Windows hosts select System32's
        # reject-everything `timeout.exe` and abort the script before the
        # first lane ran. Pin the body's bound line and its GNU-ness probe so
        # both regressions turn red; call-site refactors cannot silence this
        # because the pins target the helper's own source.
        helper_text = (ROOT / "scripts/run-user-journey-tests.sh").read_text(
            encoding="utf-8"
        )
        self.assertIn(
            'timeout --kill-after=15 "$secs" "$@"',
            helper_text,
            "run_with_timeout must actually bound its command — it is the only per-leg bound the journey npm/pip lanes have",
        )
        self.assertIn(
            "timeout --version >/dev/null 2>&1",
            helper_text,
            "run_with_timeout must probe GNU-ness with `timeout --version`, not command -v existence (System32's timeout.exe rejects the GNU flags)",
        )
        # Review P2 @a6d2a789a: without GNU timeout the wrapper must still
        # honor the requested budget through the perl polling deadline — the
        # package's test:user-journey entry reaches two npm installations at
        # 1800s with no outer CI job cap, and the pinned npm's fetch-timeout
        # is a socket-IDLE bound installed only after connect. The fallback
        # must apply the same deadline contract as npm-ci-bounded.sh, and a
        # failed exec must not read as success.
        # Review P2 @1b2e4ce53: the fallback must enforce the deadline by
        # waitpid polling + SIGKILL, not by alarm — perlport marks alarm
        # across exec unreliable on native Win32 perl builds, and that was
        # measured as a real miss on the supported Windows Git Bash lane (a
        # 1s budget returned success after ~3s under the alarm one-liner).
        # Pin the polling markers so a regression back to alarm semantics
        # (or a dropped kill/124) turns red.
        for marker in (
            "use POSIX qw(WNOHANG);",
            "waitpid($pid, WNOHANG)",
            "kill 9, $pid;",
            "exit 124",
            "exec(@ARGV) or exit 127",
            # Review P2 @28b3a416c: native Win32 perl's fork returns a
            # pseudo-process whose ID is not the real exec'd command
            # (perlfork#exec), so the port branch must select the documented
            # system(1, LIST) background-spawn contract there.
            'my $win = ($^O eq "MSWin32");',
            "system 1, @ARGV;",
            # Review P2 @61f8bdd80: the deadline kill must be TREE-wide — a
            # direct-child-only SIGKILL orphans npm's install children, which
            # keep working after the caller reports the deadline failure.
            "setpgrp(0, 0);",
            "kill 9, -$pid",
            'system("taskkill", "/T", "/F", "/PID", $pid)',
        ):
            self.assertIn(
                marker,
                helper_text,
                f"run_with_timeout's no-GNU-timeout fallback must enforce the perl polling deadline ({marker!r} missing): fork + waitpid polling + SIGKILL at the budget, exit 124 on expiry, 127 on failed exec, and the MSWin32 system-1 spawn branch",
            )


class PipCiBoundsPolicyTests(unittest.TestCase):
    """Every pip install lane in CI and the journey script carries a per-leg timeout bound.

    The r6 wave bounded the pip lanes under their job caps (pr-check 300s,
    journey 1800s) in the same wedged-registry hang class the npm lanes
    cover, but only the npm lanes got a gate walker — the r10 review showed
    stripping the pip timeout kept the gate suite green. This class mirrors
    NpmCiBoundsPolicyTests' walker for the pip lanes: a lane regressing to a
    bare `pip install` re-opens the hang, and a new workflow or journey lane
    is covered the moment it appears (the lane-count pin forces this class to
    be extended, not silently bypassed, when a new lane ships).
    """

    def test_every_pip_install_lane_is_timeout_bounded(self):
        # The r16 review closed the npm walker's lone-lane asymmetry: this
        # walker now covers every file in the shared bounds-walker
        # discovery — workflows, scripts/, scripts/ci/, scripts/asr/ (the
        # journey lane lives there), pinvou3-app/scripts/, and (r17 review)
        # the script-source extensions scripts/**/*.py, *.ps1 and *.mjs —
        # so a future script lane is covered the moment it appears.
        paths = _bounds_walker_paths()
        self.assertGreaterEqual(len(paths), 20, "pip walker lost its scripts coverage")
        seen = 0
        for path in paths:
            self.assertTrue(path.exists(), f"{path} is missing")
            for stripped in _invocation_lines(path):
                # The match consumes the `python3 -m` prefix (and accepts the
                # `-mpip` spelling), so the bound must END the head: a decoy
                # invocation followed by `true && pip …` cannot satisfy the
                # anchor. The r15 review found the previous any-in-head
                # search accepted `env timeout … 300 true && pip install …`
                # with pip running unbounded, and the unjoined line scanner
                # false-red on a legitimately reflowed lane.
                pip_match = re.search(_PIP_INSTALL_LANE_RX, stripped)
                if not pip_match:
                    continue
                seen += 1
                head = stripped[:pip_match.start()]
                self.assertRegex(
                    head,
                    _LANE_HEAD_BOUND_RX,
                    f"{path.name}: pip install lane without a timeout bound before the invocation: {stripped!r}",
                )
        self.assertEqual(
            seen, 2,
            "expected exactly 2 pip install lanes (pr-check fast-gate + journey); "
            "a new lane must carry the same per-leg bound and extend this pin",
        )

    def test_pip_lane_matcher_holds_both_interpreter_spellings(self):
        # r16 review NIT (companion to the npm space-form probe): the bare
        # `python -m pip` spelling and a script lane outside the old walk
        # were both latent evasions. The matcher must match both interpreter
        # spellings and demand the bound at the head end; non-install pip
        # uses stay unmatched.
        def lane(line, message):
            match = re.search(_PIP_INSTALL_LANE_RX, line)
            self.assertIsNotNone(match, f"{message}: lane not matched: {line!r}")
            self.assertRegex(
                line[: match.start()],
                _LANE_HEAD_BOUND_RX,
                f"{message}: bound not required at the head end: {line!r}",
            )

        lane("timeout --kill-after=15 300 python3 -m pip install --quiet x", "python3 form")
        lane("run_required run_with_timeout 1800 python -m pip install --quiet x", "bare python form")
        lane("timeout --kill-after=15 300 python3 -mpip install x", "-mpip form")
        for stripped_line in (
            "python3 -m pip install --quiet x",
            "python -m pip install --quiet x",
            "timeout 300 python3 -m pip install --quiet x",
        ):
            match = re.search(_PIP_INSTALL_LANE_RX, stripped_line)
            self.assertIsNotNone(match, f"decoy lane not matched: {stripped_line!r}")
            with self.assertRaises(AssertionError):
                self.assertRegex(stripped_line[: match.start()], _LANE_HEAD_BOUND_RX)
        self.assertIsNone(re.search(_PIP_INSTALL_LANE_RX, "python3 -m pip list"))
        self.assertIsNone(re.search(_PIP_INSTALL_LANE_RX, "pip --version"))


class CurlBoundsPolicyTests(unittest.TestCase):
    """Every curl lane in CI and the scripts carries both per-transfer time bounds.

    The r15/r16 fixwaves added `--connect-timeout` + `--max-time` to every
    live curl site, but no test enforced it: the only pinned lane was the
    bridge-prep download (test_bridge_prep_npm_ci_lanes_are_bounded), so
    reverting any single curl to unbounded shipped this suite green — the
    same wedged-endpoint hang class the npm/pip walkers exist for, one
    regressible lane at a time. This walker walks the shared bounds-walker
    discovery (same file sets as the npm/pip walkers) and requires BOTH
    bounds on every curl lane, in either flag attachment form, any order.
    """

    # (file, count) of curl lanes the discovery must see; a new lane must
    # carry both bounds (the walker enforces that by itself) and extend
    # this inventory so the pin cannot rot into a silent no-op.
    EXPECTED_LANE_COUNT = 13

    def test_every_curl_lane_is_double_time_bounded(self):
        paths = _bounds_walker_paths()
        self.assertGreaterEqual(len(paths), 50, "curl walker lost its coverage")
        seen = 0
        for path in paths:
            for stripped in _invocation_lines(path):
                violation = _curl_lane_violation(stripped)
                if violation is not None:
                    self.fail(f"{path.name}: {violation}")
                if re.search(_CURL_LANE_RX, stripped):
                    seen += 1
        self.assertEqual(
            seen, self.EXPECTED_LANE_COUNT,
            "expected exactly 13 curl lanes (pr-check x2, release-packages, "
            "secret-scan, fetch-connectors, loongarch64-sysroot x3, "
            "loongarch64-toolchain, ci-libpipewire-build, setup-sensevoice x2, "
            "prepare-codex-bridge-runtime); a new lane must carry both bounds "
            "and extend this pin",
        )

    def test_curl_lane_matcher_holds_both_flag_attachment_forms(self):
        # r17 review regression pin, in the shape of the npm/pip matcher
        # probes: the live lane shapes (space form, attached `=` form, any
        # flag order, continuation-joined wraps) pass only with BOTH bounds;
        # every stripped-bound variant must red; and the non-lane mentions
        # the repo actually contains (requirement lists, apt install lines,
        # quoted prose) must stay unmatched so the walker cannot false-red
        # on them and get muted.
        # Bounded live shapes (both forms, any order):
        self.assertIsNone(_curl_lane_violation(
            "curl --retry 3 --connect-timeout 15 --max-time 120 -fsSL"
            ' -o /tmp/gitleaks.tgz "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/x.tgz"'
        ))
        self.assertIsNone(_curl_lane_violation(
            "curl --proto '=https' --tlsv1.2 --location --silent --show-error --fail"
            " --retry 3 --retry-delay 2 --max-time 600 --connect-timeout 15"
            ' -o "$release_file" "$release_url"'
        ))
        self.assertIsNone(_curl_lane_violation(
            "curl --max-time=600 --connect-timeout=15 -fsSL https://example.com/x.tgz"
        ))
        self.assertIsNone(_curl_lane_violation(
            "if curl --fail --location --retry 2 --connect-timeout 15 --max-time 600"
            ' "$base_url/$node_archive" --output "$node_archive_path"; then'
        ))
        # Unbounded variants must red, naming the missing bound:
        self.assertEqual(
            _curl_lane_violation("curl -fsSL https://example.com/model.tgz"),
            "curl lane missing --connect-timeout <n> and --max-time <n>:"
            " 'curl -fsSL https://example.com/model.tgz'",
        )
        self.assertEqual(
            _curl_lane_violation("curl --connect-timeout 15 -fsSL https://example.com"),
            "curl lane missing --max-time <n>:"
            " 'curl --connect-timeout 15 -fsSL https://example.com'",
        )
        self.assertEqual(
            _curl_lane_violation("curl --max-time 120 -fsSL https://example.com"),
            "curl lane missing --connect-timeout <n>:"
            " 'curl --max-time 120 -fsSL https://example.com'",
        )
        # Command-prefix shapes still match (and their bounds are demanded):
        self.assertIsNotNone(
            re.search(_CURL_LANE_RX, "sudo curl -fsSL https://example.com"),
            "sudo-prefixed curl must stay a lane",
        )
        self.assertIsNotNone(
            _curl_lane_violation("xargs curl -fsSL https://example.com"),
            "xargs-fed curl must stay a lane",
        )
        # Not lanes — the non-invocation mentions in the live repo:
        self.assertIsNone(
            _curl_lane_violation("for command_name in curl tar sha256sum strings; do"),
            "a requirement list is not a curl lane",
        )
        self.assertIsNone(
            _curl_lane_violation("required_commands=(node curl tar install mktemp)"),
            "a dependency list is not a curl lane",
        )
        self.assertIsNone(
            _curl_lane_violation(
                "sudo apt-get install -y --no-install-recommends meson"
                " ninja-build ca-certificates curl"
            ),
            "an install line ending in the bare word curl is not a lane",
        )
        self.assertIsNone(
            _curl_lane_violation(
                'echo "缺少 $t — 请先: sudo apt install build-essential git curl" >&2'
            ),
            "quoted prose naming curl is not a lane",
        )

    def test_bounds_walker_discovery_covers_script_source_extensions(self):
        # r17 review: every bounds walker scanned only workflows + *.sh
        # lanes, so a lane inside scripts/**/*.py, *.ps1 (e.g.
        # build-windows-ota.ps1) or *.mjs escaped all of them. Prove the
        # shared discovery now returns those extensions and that the
        # walkers catch synthetic lanes inside them (scripts/tests/ itself
        # stays excluded — these probe strings must not become lanes).
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ops_dir = root / "scripts/ops"
            ops_dir.mkdir(parents=True)
            py_lane = ops_dir / "fetch-model.py"
            py_lane.write_text(
                "SUBPROCESS = 'npm --prefix pinvou3-app ci'\n"
                "run('curl -fsSL https://example.com/model.tgz')\n",
                encoding="utf-8",
            )
            ps1_lane = ops_dir / "build-windows-ota.ps1"
            ps1_lane.write_text(
                "Invoke-Expression 'curl -fsSL -o ota.zip https://example.com/ota.zip'\n",
                encoding="utf-8",
            )
            mjs_lane = ops_dir / "check-lanes.mjs"
            mjs_lane.write_text(
                "const CMD = 'python3 -m pip install --quiet wheel';\n",
                encoding="utf-8",
            )

            paths = _bounds_walker_paths(root)
            for lane_file in (py_lane, ps1_lane, mjs_lane):
                self.assertIn(lane_file, paths, f"discovery missed {lane_file.name}")

            # The .py file's two lanes are visible to the npm and curl
            # walkers, and the npm walker reds on the unbounded npm lane.
            py_lines = _invocation_lines(py_lane)
            self.assertTrue(
                any(re.search(_NPM_CI_LANE_RX, line) for line in py_lines),
                "npm walker matcher must see lanes inside .py script sources",
            )
            self.assertEqual(
                sum(_curl_lane_violation(line) is not None for line in py_lines), 1,
                "curl walker must flag the unbounded .py lane",
            )
            with self.assertRaises(AssertionError):
                NpmCiBoundsPolicyTests()._assert_lanes_bounded(py_lane)
            # The .ps1 and .mjs lanes are visible to the curl and pip
            # matchers respectively.
            ps1_lines = _invocation_lines(ps1_lane)
            self.assertTrue(
                any(_curl_lane_violation(line) is not None for line in ps1_lines),
                "curl walker must flag the unbounded .ps1 lane",
            )
            self.assertTrue(
                any(re.search(_PIP_INSTALL_LANE_RX, line) for line in _invocation_lines(mjs_lane)),
                "pip walker matcher must see lanes inside .mjs script sources",
            )


class TestedSourceRouteCoverageTests(unittest.TestCase):
    """Curated source -> contract test -> CI job route cross-checks (#963 review).

    `required-gate` accepts `skipped` for path-gated jobs, so a source-only edit
    whose paths match no filter group gating a job that runs the contract test
    can merge green. Rather than parsing arbitrary JS readFileSync expressions,
    pin the concrete asserted source paths and the step/job that executes them.
    """

    def setUp(self):
        self.workflow = PR_WORKFLOW.read_text(encoding="utf-8")
        self.changes = _changes_block(self.workflow)
        self.required_gate = _without_yaml_comments(
            _extract_job_block(self.workflow, "required-gate")
        )
        self.package_json = json.loads(
            (ROOT / "pinvou3-app/package.json").read_text(encoding="utf-8")
        )

    def _assert_runner_covers(self, source, test, job, fragment, auto_discovery):
        job_block = _extract_job_block(self.workflow, job)
        self.assertIn("needs: changes", job_block)
        self.assertIn("- " + job + "\n", self.required_gate)

        job_if = _extract_job_level_if(job_block)
        groups = re.findall(
            r"needs\.changes\.outputs\.([A-Za-z0-9_]+) == 'true'", job_if
        )
        self.assertTrue(groups, f"{job} must be gated on changes filter groups")

        matches = [
            text
            for _name, text in _steps_of(job_block)
            if fragment in _without_inline_comments(text)
        ]
        self.assertEqual(
            len(matches), 1,
            f"{job} must run {test} via exactly one active step matching {fragment!r}",
        )
        self.assertIsNone(
            re.search(r"^ {8}if:", matches[0], re.M),
            f"{job} step running {test} must not carry its own skip `if:`",
        )

        if auto_discovery:
            scripts = self.package_json["scripts"]
            self.assertIn("npm run test:node", scripts["test"])
            self.assertTrue(scripts["test:node"].startswith("node --test"))
            self.assertIsNone(
                re.search(r"\.test\.[cm]?js\b", scripts["test:node"]),
                "test:node must rely on default test discovery for this mapping",
            )
            self.assertTrue(test.startswith("pinvou3-app/tests/"))

        patterns_by_group = {
            group: _extract_quoted_paths(_dorny_filter_group(self.changes, group))
            for group in groups
        }
        self.assertTrue(
            (ROOT / source).is_file(), f"mapped source no longer exists: {source}"
        )
        covering = [
            group
            for group, patterns in patterns_by_group.items()
            if _matches_paths_filter(source, patterns)
        ]
        self.assertTrue(
            covering,
            f"{source} changes match no changes group gating {job}, "
            f"which runs {test}; edit-only PRs for it would skip {job} "
            f"(and required-gate accepts skipped)",
        )
        return patterns_by_group

    def test_contract_test_sources_trigger_a_job_running_that_test(self):
        cases = [
            (
                "pinvou3-app/scripts/engine-startup-report.mjs",
                "pinvou3-app/tests/engine_startup_report.test.mjs",
                "frontend-test",
                "npm test",
                True,
            ),
            (
                "pinvou3-app/scripts/audit-compat.mjs",
                "pinvou3-app/tests/compat_audit.test.mjs",
                "frontend-test",
                "npm test",
                True,
            ),
            (
                "pinvou3-app/src-tauri/src/platform/capabilities.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/features/codex_acp/mod.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/features/codex_acp/install.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/features/codex_acp/platform/mod.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/features/codex_acp/platform/windows.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/platform/os/windows/windows_path.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/platform/process.rs",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/scripts/tauri/build.js",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/scripts/tauri/codex-bridge.js",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/scripts/codex-bridge-runtime/package.json",
                "pinvou3-app/tests/codex_acp_windows_contract.test.js",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/resources/platforms/linux/knowledge-host/pinvou-knowledge-host-helper",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/scripts/tauri/knowledge-host.js",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/src-tauri/config/platforms/linux/tauri.conf.json",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/app/commands/shared_knowledge_host.rs",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/src-tauri/src/features/shared_knowledge_host/platform/linux.rs",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/src/features/remote-knowledge/RemoteKnowledgeView.jsx",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/run-dev.sh",
                "pinvou3-app/tests/knowledge_host_packaging.test.mjs",
                "release-contract-test",
                "npm --prefix pinvou3-app run test:knowledge-host-packaging",
                False,
            ),
            (
                "pinvou3-app/src-tauri/rust-toolchain.toml",
                "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                "windows-rustup-repair-test",
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/scripts/ci/ensure-rust-toolchain.ps1",
                "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                "windows-rustup-repair-test",
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/tests/windows_rustup_repair_smoke.ps1",
                "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                "windows-rustup-repair-test",
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/package.json",
                "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                "windows-rustup-repair-test",
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                False,
            ),
            (
                "pinvou3-app/src-tauri/scripts/rustc-stack-wrapper-select.sh",
                "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                "windows-rustup-repair-test",
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                False,
            ),
            (
                ".gitignore",
                "pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                "windows-rustup-repair-test",
                "node --test pinvou3-app/tests/windows_rust_toolchain_contract.test.js",
                False,
            ),
            # Round-16 review of PR #965 (P2): a change confined to the gate
            # script matched no filter group gating frontend-test, so the job
            # that runs both ledger checks (and the node suite containing
            # fix965_ci_fixture_ledger_gate.test.mjs) was silently skipped.
            # The suite rides npm test auto-discovery; the two direct gate
            # steps carry the deliberate !cancelled() if and are pinned by
            # FrontendFixtureLedgerGatePolicyTests.
            (
                "scripts/ci/check_fixture_ledger.mjs",
                "pinvou3-app/tests/fix965_ci_fixture_ledger_gate.test.mjs",
                "frontend-test",
                "npm test",
                True,
            ),
            # Same round-16 review: the observer helper is consumed by a
            # win32-only test of browser_wrapper_windows_lifecycle.test.mjs, so
            # only windows-codex-runtime-test executes it for real; a
            # helper-only PR matched the Ubuntu frontend filter but neither
            # Windows filter.
            (
                "pinvou3-app/tests/helpers/browser-prepare-phase-observer.mjs",
                "pinvou3-app/tests/browser_wrapper_windows_lifecycle.test.mjs",
                "windows-codex-runtime-test",
                "node --test pinvou3-app/tests/browser_wrapper_windows_lifecycle.test.mjs",
                False,
            ),
        ]
        # Also pin the dedicated job-specific source routes (build.js,
        # package.json, scripts/tauri/**, etc.) without duplicating runner checks.
        seen = set()
        for case in cases:
            key = (case[0], case[2])
            if key in seen:
                continue
            seen.add(key)
            self._assert_runner_covers(*case)

    def test_frontend_mapping_covers_drafts_and_dropped_entry_fails(self):
        job_if = _extract_job_level_if(_extract_job_block(self.workflow, "frontend-test"))
        self.assertNotIn("draft", job_if)
        patterns = _extract_quoted_paths(_dorny_filter_group(self.changes, "frontend"))
        source = "pinvou3-app/scripts/engine-startup-report.mjs"
        self.assertTrue(_matches_paths_filter(source, patterns))
        self.assertFalse(
            _matches_paths_filter(
                source, [p for p in patterns if p != source]
            ),
            "without its explicit filter entry engine-startup-report.mjs matches nothing",
        )

    def _assert_exact_run_step(self, job_block, step_name, expected_run,
                               expected_working_directory=None):
        # Exact `run:` body equality closes every suffix-based exit swallow
        # (`|| true`, `|| echo x`, `; true`, `|| exit 0`), multi-command
        # masking and block-scalar wrapping in one check; `_step_named`
        # raises unless the step name occurs exactly once (also catching
        # step deletion and decoy duplicates).
        step = _step_named(job_block, step_name)
        clean = _without_inline_comments(step)
        self.assertEqual(
            re.findall(r"^ {8}run:[ \t]*(.*)$", clean, re.M),
            [expected_run],
            f"step {step_name!r} must run exactly {expected_run!r} via one run: line",
        )
        self.assertIsNone(
            re.search(r"^ {8}if:", step, re.M),
            f"step {step_name!r} must not carry its own skip `if:`",
        )
        self.assertNotIn(
            "continue-on-error",
            clean,
            f"step {step_name!r} must not set continue-on-error",
        )
        if expected_working_directory is not None:
            self.assertEqual(
                re.findall(r"^ {8}working-directory:[ \t]*(.*)$", clean, re.M),
                [expected_working_directory],
                f"step {step_name!r} must keep working-directory {expected_working_directory!r}",
            )
        return step

    def test_windows_new_contract_steps_pin_exact_run_and_filters(self):
        job = "windows-codex-runtime-test"
        job_block = _extract_job_block(self.workflow, job)
        self.assertIn("needs: changes", job_block)
        self.assertIn("- " + job + "\n", self.required_gate)
        pinned = (
            (
                "Pet asset validation gate suite",
                "npm --prefix pinvou3-app run test:pet-asset-gate",
            ),
            (
                "Codex ACP Windows source contract",
                "node --test pinvou3-app/tests/codex_acp_windows_contract.test.js",
            ),
            (
                "Tauri effective config contract on Windows",
                "npm --prefix pinvou3-app run test:tauri-effective-config",
            ),
        )
        for step_name, run_cmd in pinned:
            self._assert_exact_run_step(job_block, step_name, run_cmd)
            run_lines = sum(
                1
                for _name, text in _steps_of(job_block)
                for line in _without_inline_comments(text).splitlines()
                if line.strip() == "run: " + run_cmd
            )
            self.assertEqual(
                run_lines, 1,
                f"{run_cmd} must be active in exactly one step of {job}",
            )

        # Each suite's test files must route through the `windows_codex`
        # dorny filter group gating `windows-codex-runtime-test` (job `if:`
        # itself is pinned verbatim in GATE_JOB_LEVEL_IFS).
        windows_codex = _extract_quoted_paths(
            _dorny_filter_group(self.changes, "windows_codex")
        )
        for entry in (
            "pinvou3-app/tests/pet_asset_validation_gate.test.mjs",
            "pinvou3-app/tests/codex_acp_*",
            "pinvou3-app/tests/tauri_effective_config.test.js",
            "pinvou3-app/scripts/validate-pet-assets.mjs",
            "pinvou3-app/scripts/tauri/effective-config.js",
        ):
            self.assertIn(entry, windows_codex)
        for test_file in (
            "pinvou3-app/tests/pet_asset_validation_gate.test.mjs",
            "pinvou3-app/tests/codex_acp_windows_contract.test.js",
            "pinvou3-app/tests/tauri_effective_config.test.js",
        ):
            self.assertTrue(
                _matches_paths_filter(test_file, windows_codex),
                f"{test_file} must match the windows_codex filter",
            )

    def test_release_staged_runtime_effective_config_step_is_pinned(self):
        # Under `node --test`, Node strips `--require-staged-runtime` from
        # child argv and tauri_effective_config.test.js falls back to a
        # synthetic fixture that exits 0 with no staged runtime. Pin the
        # verbatim direct-`node` invocation (no wrapper), its working
        # directory, no step skip/failure-swallowing keys, and ordering
        # strictly after `npm run runtime:windows:stage`.
        release_text = RELEASE_WORKFLOW.read_text(encoding="utf-8")
        job_block = _extract_job_block(release_text, "build-windows-x64")
        stage_name = "展开 Windows 独立运行时并写入 descriptor"
        check_name = "已 staging Windows 运行时有效配置契约"
        self._assert_exact_run_step(
            job_block,
            stage_name,
            "npm run runtime:windows:stage",
            expected_working_directory="pinvou3-app",
        )
        self._assert_exact_run_step(
            job_block,
            check_name,
            "node tests/tauri_effective_config.test.js --require-staged-runtime",
            expected_working_directory="pinvou3-app",
        )
        names = [name for name, _text in _steps_of(job_block)]
        self.assertLess(
            names.index(stage_name),
            names.index(check_name),
            "staged-runtime config check must run after runtime:windows:stage",
        )


class FrontendFixtureLedgerGatePolicyTests(unittest.TestCase):
    """Pin the frontend-test fixture ledger / smoke evidence gate wiring (PR #965)."""

    PREP = "准备 fixture 回执台账与 fixture 根目录"
    NPM_TEST = "前端逻辑测试 (pet 全套 + diff parser + markdown)"
    AFTER_TEST = "校验 fixture 回执台账非空"
    BROWSER_PREP = "准备浏览器"
    READY_SMOKE = "Ready PR 定向浏览器 smoke"
    MQ_SMOKE = "Merge Queue diff-selected browser smoke"
    AFTER_SMOKE = "校验浏览器 smoke 证据与 fixture 清理"
    SYMLINK = "清理 fixture 证据目录中的符号链接"
    UPLOAD = "上传 fixture 证据 (回执台账与浏览器诊断)"

    POST_SMOKE_IF = (
        "if: ${{ !cancelled() && (github.event_name == 'merge_group' || github.event.pull_request.draft == false) }}"
    )

    def setUp(self):
        self.text = PR_WORKFLOW.read_text(encoding="utf-8")
        self.job_block = _extract_job_block(self.text, "frontend-test")
        self.steps = _steps_of(self.job_block)
        self.names = [name for name, _ in self.steps]

    def test_frontend_checkout_keeps_full_history_for_gate_diff(self):
        self.assertEqual(self.job_block.count("uses: actions/checkout"), 1)
        start = self.job_block.index("uses: actions/checkout")
        step_start = self.job_block.rfind("\n      - ", 0, start)
        next_step = self.job_block.find("\n      - ", start)
        self.assertGreater(step_start, -1)
        end = next_step if next_step != -1 else len(self.job_block)
        lines = [line.strip() for line in self.job_block[step_start:end].splitlines()]
        self.assertIn("with:", lines)
        self.assertIn("fetch-depth: 0", lines)

    def index(self, name):
        self.assertEqual(
            self.names.count(name), 1, f"expected exactly one step named {name!r}"
        )
        return self.names.index(name)

    def body(self, name):
        return self.steps[self.index(name)][1]

    def clean_body(self, name):
        body = self.body(name)
        self.assertNotIn("continue-on-error", body, f"{name} must not use continue-on-error")
        self.assertNotIn("|| true", body, f"{name} must not swallow failure with || true")
        return body

    def assert_lines(self, body, lines):
        stripped = [line.strip() for line in body.splitlines()]
        for line in lines:
            self.assertIn(line, stripped, f"missing pinned line {line!r} in:\n{body}")

    def test_prep_exports_exact_runner_temp_paths_and_fails_on_stale_ledger(self):
        body = self.clean_body(self.PREP)
        self.assert_lines(body, [
            'ledger="${{ runner.temp }}/pinvou-ci-ledger"',
            'fixture_root="${{ runner.temp }}/pinvou-ci-fixtures"',
            'mkdir -p "$ledger" "$fixture_root"',
            'stale="$(find "$ledger" -mindepth 1 -print -quit)"',
            'if [ -n "$stale" ]; then',
            "exit 1",
            'echo "PINVOU_CI_RESOURCE_LEDGER=$ledger" >> "$GITHUB_ENV"',
            'echo "PINVOU_CI_FIXTURE_ROOT=$fixture_root" >> "$GITHUB_ENV"',
        ])
        self.assertNotIn(
            "\n        if:", body, "prep step must not be skippable via an if: condition"
        )
        self.assertEqual(body.count(">> \"$GITHUB_ENV\""), 2)

    def test_after_test_check_pins_if_env_and_command(self):
        body = self.clean_body(self.AFTER_TEST)
        self.assert_lines(body, [
            "if: ${{ !cancelled() }}",
            "EXPECTED_PINVOU_CI_RESOURCE_LEDGER: ${{ runner.temp }}/pinvou-ci-ledger",
            "EXPECTED_PINVOU_CI_FIXTURE_ROOT: ${{ runner.temp }}/pinvou-ci-fixtures",
            "run: node ../scripts/ci/check_fixture_ledger.mjs after-test",
        ])
        self.assertEqual(_step_if_tokens(body), "${{ !cancelled() }}")
        self.assertEqual(body.count("run:"), 1)

    def test_smoke_conditions_and_after_smoke_step_match_draft_skip(self):
        ready_if = _step_if_tokens(self.clean_body(self.READY_SMOKE))
        mq_if = _step_if_tokens(self.clean_body(self.MQ_SMOKE))
        browser_if = _step_if_tokens(self.clean_body(self.BROWSER_PREP))
        self.assertEqual(
            ready_if, "${{ github.event_name == 'pull_request' && github.event.pull_request.draft == false }}"
        )
        self.assertEqual(mq_if, "${{ github.event_name == 'merge_group' }}")
        smoke_union = "github.event_name == 'merge_group' || github.event.pull_request.draft == false"
        self.assertEqual(browser_if, "${{ " + smoke_union + " }}")

        body = self.clean_body(self.AFTER_SMOKE)
        self.assert_lines(body, [
            "if: ${{ !cancelled() && (" + smoke_union + ") }}",
            "EXPECTED_PINVOU_CI_RESOURCE_LEDGER: ${{ runner.temp }}/pinvou-ci-ledger",
            "EXPECTED_PINVOU_CI_FIXTURE_ROOT: ${{ runner.temp }}/pinvou-ci-fixtures",
            "BASE_SHA: ${{ github.event_name == 'merge_group' && github.event.merge_group.base_sha || github.event.pull_request.base.sha }}",
            "HEAD_SHA: ${{ github.event_name == 'merge_group' && github.event.merge_group.head_sha || github.event.pull_request.head.sha }}",
            "run: node ../scripts/ci/check_fixture_ledger.mjs after-smoke",
        ])
        self.assertEqual(_step_if_tokens(body), "${{ !cancelled() && (" + smoke_union + ") }}")
        self.assertIn("!cancelled()", self.POST_SMOKE_IF)
        self.assertNotIn("false", _step_if_tokens(body).replace("draft == false", ""))

    def test_symlink_cleanup_immediately_precedes_upload(self):
        body = self.clean_body(self.SYMLINK)
        self.assert_lines(body, [
            "if: ${{ always() }}",
            "PINVOU_CI_RESOURCE_LEDGER: ${{ runner.temp }}/pinvou-ci-ledger",
            "PINVOU_CI_FIXTURE_ROOT: ${{ runner.temp }}/pinvou-ci-fixtures",
            'find "$PINVOU_CI_RESOURCE_LEDGER" "$PINVOU_CI_FIXTURE_ROOT" -xdev -type l -print -delete',
        ])
        self.assertEqual(_step_if_tokens(body), "${{ always() }}")
        self.assertEqual(self.index(self.UPLOAD) - self.index(self.SYMLINK), 1)

    def test_upload_step_pins_if_action_and_runner_temp_paths(self):
        body = self.clean_body(self.UPLOAD)
        self.assert_lines(body, [
            "if: ${{ always() }}",
            "uses: actions/upload-artifact@v7",
            "${{ runner.temp }}/pinvou-ci-ledger",
            "${{ runner.temp }}/pinvou-ci-fixtures",
        ])
        self.assertEqual(_step_if_tokens(body), "${{ always() }}")
        match = re.search(
            r"^          path: \|\n((?:            .*\n)+)", body, flags=re.MULTILINE
        )
        self.assertIsNotNone(match, "upload with.path block must be pinned")
        path_lines = [line.strip() for line in match.group(1).splitlines() if line.strip()]
        self.assertEqual(path_lines, [
            "${{ runner.temp }}/pinvou-ci-ledger",
            "${{ runner.temp }}/pinvou-ci-fixtures",
        ])

    def test_strict_step_ordering_and_gate_script_location(self):
        ordered = [
            self.NPM_TEST,
            self.AFTER_TEST,
            self.BROWSER_PREP,
            self.READY_SMOKE,
            self.MQ_SMOKE,
            self.AFTER_SMOKE,
            self.SYMLINK,
            self.UPLOAD,
        ]
        indices = [self.index(name) for name in ordered]
        self.assertEqual(
            indices, sorted(indices), f"steps out of required order: {indices}"
        )
        self.assertGreater(self.index(self.AFTER_TEST), self.index(self.NPM_TEST))
        self.assertGreater(self.index(self.AFTER_SMOKE), self.index(self.MQ_SMOKE))
        self.assertGreater(self.index(self.AFTER_SMOKE), self.index(self.READY_SMOKE))

        script = ROOT / "scripts/ci/check_fixture_ledger.mjs"
        self.assertTrue(script.is_file(), f"missing gate script {script}")
        script_text = script.read_text(encoding="utf-8")
        self.assertNotIn("RUNNER_TEMP", script_text)
        self.assertNotIn("os.tmpdir", script_text)
        self.assertIn("selectFrontendSmokes", script_text)
        self.assertIn("process.env.BASE_SHA", script_text)
        self.assertIn("process.env.HEAD_SHA", script_text)
        self.assertIn("requireSmokeEvidence = coverage.wrappedCount > 0", script_text)

    def test_workflow_never_sets_the_gate_diff_path_injection_variable(self):
        # PINVOU_CI_GATE_DIFF_PATHS is the test-only injection knob in
        # check_fixture_ledger.mjs: when set, the gate consumes the provided
        # diff paths instead of computing the real base..head git diff. It
        # exists so cross-platform tests can drive smoke selection
        # deterministically; production CI must always compute the real
        # diff, so the workflow may never reference the variable.
        self.assertNotIn(
            "PINVOU_CI_GATE_DIFF_PATHS",
            self.text,
            "pr-check.yml must never reference the test-only diff injection variable",
        )
        # Keep the assertion non-vacuous: the knob must stay declared in the
        # gate script itself (it is consumed by the node gate tests).
        script = ROOT / "scripts/ci/check_fixture_ledger.mjs"
        self.assertIn(
            "PINVOU_CI_GATE_DIFF_PATHS",
            script.read_text(encoding="utf-8"),
            "the test-only diff injection knob must stay declared in the gate script",
        )


if __name__ == "__main__":
    unittest.main()
