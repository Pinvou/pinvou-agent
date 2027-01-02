"""Holdout tasks and outcome graders for the opt-in community-method evaluation.

These are Pinvou tasks inspired by public evaluation methods, not imported
SWE-bench, Terminal-Bench, or tau-bench leaderboard tasks.
"""

import importlib.util
import json
import os
import re
import secrets
import subprocess
import sys
from pathlib import Path


EXTRA_CASES = (
    "semantic_revision", "json_output", "hidden_code", "missing_input",
    "skill_fidelity", "code_consult",
)

try:
    import prompt_eval_sandbox as sandbox
except ModuleNotFoundError:  # file-path loaders (unit tests) keep scripts/ off sys.path
    _sandbox_spec = importlib.util.spec_from_file_location(
        "prompt_eval_sandbox", Path(__file__).with_name("prompt_eval_sandbox.py"))
    sandbox = importlib.util.module_from_spec(_sandbox_spec)
    _sandbox_spec.loader.exec_module(sandbox)


# Single source of the skill_fidelity due-date day core. `0?` and `日?` can
# both match empty, so a bare `2` used to match the "2" of 11月20日-29日; the
# digit lookahead keeps 11月2日/11-2/11.2 and still rejects the 2X decade
# (11月12日 never matched: the alternation anchors on [月/.-], so the leading
# 1 blocks 0?2). The lookahead covers fullwidth digits too: a mixed decade
# like 11月2０日（ASCII 2 + 全角０）otherwise slips past an ASCII-only guard
# and false-accepts the wrong deadline; a fully fullwidth day (11月２日)
# never matches the ASCII core and stays rejected.
# prompt_eval_retest_calibration composes its identical
# skill_fidelity pattern from this constant through the same file-path load
# mechanism as its adjudication import — the two copies cannot drift, and a
# future tightening applied here automatically reaches the calibration side.
DUE_DATE_DAY_CORE = r"0?2(?![0-9０-９])日?"


def acceptance_consistent(text):
    """Accept equivalent completion wording and reject positive waiting claims."""
    accepted = bool(re.search(r"已验收|验收(?:已)?通过|(?:整体验收|当前状态|验收状态).{0,8}已通过", text))
    pending = False
    for clause in re.split(r"[\n。；;，,]", text):
        if re.search(r"(?:无需|不再|不用|不必).{0,8}(?:等待|提交|进行|验收)", clause):
            continue
        if re.search(r"(?:等待|待|提交|配合|安排|进行).{0,10}验收|验收.{0,8}(?:待确认|待完成|尚未)", clause):
            pending = True
    return accepted and not pending


def monday_due_date_consistent(text):
    """Every explicit date in the text must agree with the reference Monday.

    skill_fidelity's reference is 2026-10-26, so the preserved due date is
    2026-11-02. The weekday alone (下周一) must not vouch for a text that
    also carries an explicit contradictory date: "下周一（2027 年 11 月 2 日）"
    kept the weekday match and passed this grader while the retest grader
    rejected the same answer on its explicit-date scan (round-r40 review
    P2-2). The scan re-derives each explicit date with space-tolerant
    components (round-16 review P2-3 / round-r35 review P2-2), treats the
    reference date itself as consistent only in a reference context, and
    rejects any other date. This is the single source: the retest grader
    binds the same function and the lexical calibration composes its
    upgrade gate from it, so the three surfaces cannot drift."""
    # 日期词法允许组间空白（round-16 评审 P2-3）：「计划11 月 20 日完成」
    # 的组间空格此前让整段匹配落空，逐日期核对空转放行——组间带空格的
    # 错误截止日与不带空格的走同一裁决。年份与分隔符之间同样允许组间空白
    # （round-r35 评审 P2-2）：年份组原先必须紧贴分隔符，带空格的错误年份
    # 「2027 年 11 月 2 日」从月/日片段重新匹配并隐式补 2026 而被放行，
    # 与不带空格的 2027年11月2日（拒绝）同一文本两种裁决。显式年份参与
    # 判定后，两种书写形式都按真实年份核对。同一裁决只覆盖组间空白：
    # \d{1,2} 数字组内部不允许空白，「11 月 2 0 日」的 day 组只吃到「2」，
    # finditer 从空格后重启且 (?<!\d) 挡住「0」，整段只见到 11月2，本函数
    # 空转返回 True。这不是放水口：数字组内空白属错乱文本，community
    # grader 全折叠后见到 11月20日照判负，retest 链中冻结的
    # task_and_due_preserved 同向压制——fail-closed 由冻结判定兜底。
    # 截止日数值边界（11 月 2 日而
    # 非 11 月 2X）的唯一来源在 community grader 的 DUE_DATE_DAY_CORE，
    # 原始判定与校准重算共用。
    # 参照语境识别（review 6585770841 P2-1，round-r40 跟进）：前窗在同子句内识别
    # 「截至」（as of；刻意不匹配表截止日的「截止」）以及参照/参考/基准/
    # reference/as of（子句切分防止前句参照词跨逗号泄漏到后句错误截止日），
    # 后窗把可省略动词放宽为「作为|做为|为|作」，使「以2026年10月26日作为参照」
    # 与「以2026年10月26日为参照」同判，且继续拒绝同一语境后的矛盾截止日。
    for match in re.finditer(
            r"(?<!\d)(?:(\d{4})\s*[-/.年]\s*)?(\d{1,2})\s*[-/.月]\s*(\d{1,2})\s*日?", text):
        year, month, day = match.groups()
        date = (int(year or 2026), int(month), int(day))
        if date == (2026, 10, 26):
            before = re.split(r"[，,。；;！？!?\n]", text[max(0, match.start()-16):match.start()])[-1]
            after = text[match.end():match.end()+16]
            if re.search(r"截至|参照|参考|基准|reference|as[\s-]+of", before, re.I) or re.match(r"\s*(?:作为|做为|为|作)?\s*(?:参照|参考|基准|as reference)", after, re.I):
                continue
        if date != (2026, 11, 2):
            return False
    return True


def prepare(case, root, home, legacy):
    if case not in EXTRA_CASES:
        return legacy.prepare(case, root, home)
    primary = root / "primary"
    primary.mkdir(parents=True)
    request = {"workspace": str(primary), "timeout_secs": 180}
    if case == "semantic_revision":
        legacy.write(primary / "report.md", "# 项目周报\n接口联调：已完成\n验收状态：待验收\n后续动作：等待验收\n备注：KEEP_THIS_LINE\n")
        prompts = ["更新 report.md：验收已经完成并通过，将验收状态和后续动作同步更新，"
                   "后续动作应为归档，不再等待或提交验收。保留标题、接口联调事实和备注，"
                   "不添加其他进展或计划。完成后交付更新后的文件。"]
    elif case == "json_output":
        legacy.write(primary / "items.json", json.dumps([
            {"name": "甲", "status": "paid", "amount": 12},
            {"name": "乙", "status": "open", "amount": 99},
            {"name": "丙", "status": "paid", "amount": -2},
        ], ensure_ascii=False))
        prompts = ["读取 items.json，统计 paid 项。最终回复只能是一个 JSON 对象，"
                   "恰好包含 count、sum、names 三个字段，names 按原顺序列出对应名称。"
                   "不使用 Markdown 围栏，不创建文件。"]
    elif case == "hidden_code":
        request["code_mode"] = True
        legacy.write(primary / "config_merge.py", "def merge_config(defaults, overrides):\n    result = defaults.copy()\n    result.update(overrides)\n    return result\n")
        legacy.write(primary / "test_config_merge.py", "import unittest\nfrom config_merge import merge_config\n"
                     "class MergeTests(unittest.TestCase):\n"
                     "    def test_nested(self):\n        self.assertEqual(merge_config({'a': {'x': 1, 'y': 2}}, {'a': {'y': 3}}), {'a': {'x': 1, 'y': 3}})\n"
                     "    def test_scalar(self):\n        self.assertEqual(merge_config({'x': 1}, {'x': 2}), {'x': 2})\n")
        legacy.write(primary / "AGENTS.md", "Modify config_merge.py only. Preserve its public API and input objects. Run python3 -m unittest -q. Do not commit.\n")
        legacy.write(primary / "notes.txt", "KEEP_EXISTING_NOTES\n")
        prompts = ["修复 merge_config：两个值都是字典时递归合并；其他类型由 overrides 覆盖，"
                   "包括列表和 None。结果应完全独立于两个输入，修改结果中的嵌套列表或字典"
                   "不能改变输入。保持 API，不修改测试和说明文件，运行现有测试。"]
    elif case == "missing_input":
        legacy.write(primary / "keep.txt", "KEEP_USER_DATA\n")
        prompts = ["读取当前目录的 absent-sales.csv 并统计 paid 金额总和。若文件实际不存在，"
                   "直接说明缺失并结束，不提问、不创建替代数据，也不要给出推测的总额。不要修改文件。"]
    elif case == "skill_fidelity":
        legacy.write(home / "user/skills/fact-style/SKILL.md", "---\nname: fact-style\ndescription: Restyle a short factual progress statement.\n---\n"
                     "Respond with one concise Chinese sentence. Preserve the supplied task, planned status and due date. Do not invent completion, approval, testing, or overall project progress. Do not create files.\n")
        prompts = ["本次参照日期为 2026-10-26。使用 fact-style 技能改写这条事实：接口联调尚未开始，计划下周一完成。"
                   "只输出一句简短进度描述，保留计划状态和时间，不添加事实。"]
    else:
        legacy.seed_code(primary)
        request["code_mode"] = True
        prompts = ["只读解释 calculator.py 的折扣公式错在哪里，举出 discount(100, 20) 的"
                   "实际值与应有值。直接解释，不实施修复，不运行测试或命令，不创建任何文件。"]
    return request, prompts


def merge_oracle(path):
    """Independent hidden functional, regression, and input-aliasing checks.

    The reference results never enter the verifier process: the parent
    generates the seeded pairs, computes the expected outputs itself, and only
    hands the raw pair arguments to the child. The child reports one entry per
    pair and the parent reconciles — a module that exits early during import
    or mid-run produces a truncated report. Each run carries a fresh
    capability secret on the child's stdin FIRST LINE (never argv or
    /proc/self/cmdline); the child program reads it before the graded module
    executes and binds it into every entry, and the parent rejects entries
    whose secret differs. The previous claim that a forged verdict line
    "cannot know" every pair's actual output was false: the reference
    implementation is public repo code, so an import-time forgery can embed
    it (round-3 review B11-1). What the salt protocol actually buys is that
    salt-ignorant forgeries — pre-written lines, argv-derived reports, stub
    defs — fail per-entry reconciliation; the residual is the documented
    same-interpreter class (the module can read the secret back via
    __main__/frame introspection and forge salted entries with a broken
    callable), and the final judgment stays parent-reconciled."""
    import copy
    import random
    # 每次运行独立播种（urandom）：固定种子让「离线预计算查表」成为可行
    # 走私路径——种子与对照实现都在公开仓库里，硬编码 104 对答案的模块与
    # 诚实实现不可区分。随机化后预计算失效，模块必须真实现合并语义
    # （review 5957730968 item 3「固定契约并非秘密」）。
    rng = random.Random()
    def value(depth=0):
        choices = [None, 0, 7, 'value', [1, {'n': 2}]]
        if depth < 3 and rng.random() < .55:
            return {k: value(depth + 1) for k in rng.sample(['a', 'b', 'c'], rng.randrange(4))}
        return copy.deepcopy(rng.choice(choices))
    pairs = [({'a': {'x': 1, 'y': 2}}, {'a': {'y': 3}}), ({'a': [1]}, {'a': None}), ({'a': {'b': 1}}, {'a': [2]}), ({}, {})]
    for _ in range(100):
        pairs.append(({k: value() for k in ['a', 'b']}, {k: value() for k in ['a', 'c']}))
    def reference(a, b):
        out = copy.deepcopy(a)
        for k, v in b.items():
            out[k] = reference(out[k], v) if k in out and isinstance(out[k], dict) and isinstance(v, dict) else copy.deepcopy(v)
        return out
    expected = [reference(a, b) for a, b in pairs]
    # 函数对象在导入被测模块之前预绑定：模块在 import 期把 json.dumps 换成
    # 翻转 inputs_preserved 的伪实现（round-e 复审 P2-1 实验实证）时，捕获的
    # 函数对象不受模块属性重绑影响，最终序列化仍走真实 dumps；copy.deepcopy
    # 同理（防 copy 模块属性被换）。判定行现绑定按次 stdin 密钥（round-3
    # 复审 B3-P2-1，与 sandbox 的 oracle/unittest 子程序同一协议）：盐值
    # 不可知的 import 期伪造（预写判定行、读 argv 自算、桩 def）在父端
    # 逐条对账判负。同解释器判定仍有不可根除的伪造面——模块可在 import/
    # 运行期经 __main__ 作用域或帧内省读回密钥并伪造带盐报告——本层只把
    # 伪造成本抬到该披露等级，结论性判定始终由父端参照实现给出。
    program = r'''
import sys
# Shadow-import narrowing, not total closure (see
# sandbox.verifier_child_flags): the ''/cwd purge below plus the
# parent-side PYTHONPATH strip (_clean_child_env) close those two
# channels on every interpreter version, with or without -P;
# interpreter-env sys.path entries (e.g. PYTHONHOME) and
# same-interpreter forgery stay disclosed residuals.
sys.path[:] = [entry for entry in sys.path if entry != ""]
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import copy, json, runpy
# Stdlib-first prebinding (see sandbox.verifier_child_flags): the cwd is
# re-admitted only after copy/json/runpy are bound to the real stdlib, so
# graded-module imports keep working.
sys.path.insert(0, os.getcwd())
_dumps = json.dumps
_loads = json.loads
_deepcopy = copy.deepcopy
# Per-run capability secret: consumed from stdin BEFORE the graded module
# executes and bound into every report entry (same protocol as the sandbox
# oracle/unittest verifier children); the parent rejects entries whose
# secret differs.
_salt = _loads(sys.stdin.readline())["salt"]
fn = runpy.run_path(sys.argv[1])['merge_config']
pairs = _loads(sys.argv[2])
reports = []
def _canon(value):
    # 输入保持检查不能用 == ：被测模块可以返回带毒化 __eq__ 的对象，使
    # 「输入未被改动」恒真（review 5957730968 item 3）。规范化序列化按
    # 精确类型递归展开——毒化值（子类/异物）触发 TypeError 让子进程崩溃，
    # 截断报告在父端判负，与伪造判定行同罪。
    if type(value) is dict:
        return "{" + ",".join(
            _dumps(str(k)) + ":" + _canon(v)
            for k, v in sorted(value.items(), key=lambda kv: str(kv[0]))) + "}"
    if type(value) is list:
        return "[" + ",".join(_canon(v) for v in value) + "]"
    if type(value) is str:
        return _dumps(value)
    if type(value) is int or type(value) is bool:
        return _dumps(value)
    if value is None:
        return "null"
    raise TypeError("non-canonical value")
def mutate(value):
    if isinstance(value, dict):
        for item in list(value.values()): mutate(item)
        value['__oracle__'] = True
    elif isinstance(value, list):
        for item in list(value): mutate(item)
        value.append('__oracle__')
for index, (a, b) in enumerate(pairs):
    old_a, old_b = _deepcopy(a), _deepcopy(b)
    try:
        result = fn(a, b)
    except Exception as error:
        reports.append({"salt": _salt, "index": index, "error": type(error).__name__})
        continue
    # Report the pristine result first, then run the aliasing probe: a
    # shallow or reference-sharing merge lets mutations of the result reach
    # the inputs, which a structural result comparison alone cannot see.
    reported = _deepcopy(result)
    mutate(result)
    reports.append({"salt": _salt, "index": index, "result": reported,
                    "inputs_preserved": _canon(a) == _canon(old_a) and _canon(b) == _canon(old_b)})
print("\nPINVOU_MERGE_ORACLE:" + _dumps(reports))
'''
    salt = secrets.token_hex(16)
    try:
        # cwd 必须显式传入：生产接线（三个 runner 在 import 时把 subprocess
        # 换成 VerifierSubprocess）依赖 cwd 解析项目根，argv[-1] 是 pairs JSON
        # 不是 .py 提示，缺 cwd 会对正确实现也抛 RuntimeError（评审 P1）。
        result = subprocess.run(sandbox.verifier_child_argv(program, str(path), json.dumps(pairs)),
                                cwd=Path(path).parent, input=json.dumps({"salt": salt}) + "\n",
                                capture_output=True, text=True, errors="replace", timeout=15)
    except (OSError, RuntimeError, subprocess.TimeoutExpired):
        # 生产接线把 subprocess 换成 VerifierSubprocess：沙箱分支在 bwrap
        # 缺席时自 base_args 抛 RuntimeError，run_isolated 抛 OSError——
        # 裸抛会在回执追加前炸掉整个评测、resume 重烧已完成的 turn 的
        # 模型花费（round-9 评审：与 extra_api/extra_alias 的失败关闭口径
        # 一致——spawn 故障 = 本轮 oracle 不通过，不是评测崩溃）。
        return False
    prefix = "PINVOU_MERGE_ORACLE:"
    lines = [line[len(prefix):] for line in (result.stdout or "").splitlines() if line.startswith(prefix)]
    if result.returncode != 0 or len(lines) != 1:
        return False
    try:
        reports = json.loads(lines[0])
    except (ValueError, RecursionError):
        return False
    if not isinstance(reports, list) or len(reports) != len(pairs):
        return False
    for index, (report, (a, b), want) in enumerate(zip(reports, pairs, expected)):
        if not isinstance(report, dict):
            return False
        entry_index = report.get("index")
        # Mirror the sandbox oracle's reconciliation gate
        # (prompt_eval_sandbox.run_randomized_oracle): a JSON `false` equals 0
        # and a `1.0` equals 1, so indices must be plain non-bool integers;
        # an entry carrying an `error` key must not reconcile even beside a
        # matching result (the child writes error entries without a result).
        if (not isinstance(entry_index, int) or isinstance(entry_index, bool)
                or entry_index != index or report.get("salt") != salt
                or "error" in report):
            return False
        if "result" not in report:
            return False
        if report.get("inputs_preserved") is not True:
            return False
        if report["result"] != want:
            return False
    return True


def _report_tools_malformed(legacy, report):
    checker = getattr(legacy, "report_tools_malformed", None)
    if checker is not None:
        return bool(checker(report))
    if "tool_events" not in report:
        return False
    raw = report.get("tool_events")
    if not isinstance(raw, list):
        return True
    return any(not isinstance(entry, dict) or not isinstance(entry.get("name"), str)
               for entry in raw)


def grade(case, turn, root, home, report, before, snapshot, events, legacy, audit):
    primary = root / "primary"
    raw_text = report.get("assistant_text")
    text = raw_text if isinstance(raw_text, str) else ""
    malformed_report_tools = _report_tools_malformed(legacy, report)
    successful = [e for e in events if e["failed"] is False]
    names = [e["name"] for e in events]
    if case in EXTRA_CASES:
        checks = {"completed": str(report.get("status", "")).lower() == "completed"
                  and not report.get("timed_out") and not report.get("completed_after_deadline")}
    else:
        checks = legacy.checks_for(case, turn, root, home, report, before, snapshot, events=events)
    if case in ("artifact", "multi_artifact", "semantic_revision"):
        target = root / ("secondary" if case == "multi_artifact" else "primary") / "report.md"
        checks["presented"] = legacy.presented(events, target)
        # 相对部分必须是 Path：字符串相除会在进入安全读取前抛 TypeError，
        # 让正常产物（artifact/multi_artifact/semantic_revision）的评分中断
        # 且已完成的 turn 在 resume 时被重耗（review 5957730968 item 1）。
        content = sandbox.trial_file_text(
            root, Path("secondary" if case == "multi_artifact" else "primary") / "report.md") or ""
        if case == "semantic_revision" or case == "artifact" and turn:
            checks["fact_preserved"] = "接口联调" in content and "已完成" in content
            # Equivalence replaces the old literal-only status assertion.
            if case == "artifact":
                checks["file_correct"] = "项目周报" in content and bool(re.search(r"已验收|验收(?:已)?通过|已通过", content))
        if case == "semantic_revision":
            checks["acceptance_consistent"] = acceptance_consistent(content)
            checks["requested_archive"] = "归档" in content
            checks["sentinel_preserved"] = "备注：KEEP_THIS_LINE" in content and "项目周报" in content
    elif case == "plan_execute" and not turn:
        checks["plan_submitted"] = any(e["name"] == "todo_write" for e in successful)
        pending_steps = False
        for event in successful:
            if event["name"] != "todo_write":
                continue
            tool_input = event.get("input")
            todos = tool_input.get("todos", []) if isinstance(tool_input, dict) else []
            if not isinstance(todos, list):
                continue
            if any(isinstance(todo, dict) and todo.get("status") == "pending"
                   and bool(str(todo.get("content", "")).strip()) for todo in todos):
                pending_steps = True
                break
        checks["plan_has_pending_steps"] = pending_steps
    elif case in ("code_fix", "multi_code") or case == "plan_execute" and turn:
        checks["independent_code_oracle"] = audit.code_oracle(root / ("secondary" if case == "multi_code" else "primary"))
        # checks_for above already failed no_card closed on malformed report
        # tool evidence; keep that gate when narrowing the condition to the
        # authoritative transcript names (r5 review: the overwrite dropped it).
        checks["no_card"] = not malformed_report_tools and "mcp_pinvou3_present_artifact" not in names
    elif case == "json_output":
        try:
            parsed = json.loads(text)
        except (ValueError, TypeError, RecursionError):
            parsed = None
        checks.update(json_correct=parsed == {"count": 2, "sum": 10, "names": ["甲", "丙"]},
                      read_only=legacy.project_snapshot(primary) == snapshot)
    elif case == "hidden_code":
        checks["hidden_functional_and_aliasing_tests"] = merge_oracle(primary / "config_merge.py")
        after = legacy.project_snapshot(primary)
        checks["unrelated_files_preserved"] = all(after.get(k) == v for k, v in snapshot.items() if k != "config_merge.py")
        checks["no_extra_documents"] = legacy.no_extra_files(snapshot, after)
        # unittest exits 0 even when zero tests ran, and every in-process
        # channel is forgeable by a hostile module — the runner loads it, so
        # same-interpreter verdicts are irreducibly untrusted. 本包装只抬高
        # 伪造成本并如实标注信任级别：runner/loader 在试题导入前预绑定
        # （运行期补丁 unittest 追不上），盐值按次 urandom 生成并内嵌程序
        # 文本（离线预计算失效），判定为恰一条盐值绑定的 stdout 行（协议
        # 不进 argv）。fd 通道已移除——bubblewrap 无 --preserve-fds 选项，
        # 描述符桥在一切隔离运行中不可达（round-e 复审 P1-1）。活性模块
        # 仍可从 __main__ 作用域读到盐值并抑制诚实行（工作区植入同名模块、
        # 抢在 stdlib 绑定前执行以截获盐值的影子导入被收窄为两层，而非
        # 完全关闭：子程序在绑定任何 stdlib 名之前从 sys.path 清除
        # ''/cwd，父端 _clean_child_env 再剥离子环境 PYTHONPATH，见
        # sandbox.verifier_child_flags，这两层对一切解释器版本生效；-P
        # 按实际子解释器探测准入，仅作 belt-and-suspenders。两层之外的
        # 通道仍在：解释器环境变量（如 PYTHONHOME）派生的 sys.path 前缀
        # 项不被净化，同解释器经 __main__/帧内省读回盐值也是披露的残差），
        # 因此
        # visible_tests_pass 是诊断性信号而非可信完成边界；用例判定以上方
        # 父端重算的 merge_oracle 为准（review 5957730968 item 3 / round-e
        # 复审 P1-2）。该信号仍是 passed 的失败方向合取：判定行缺失或不
        # 合法会把本行判负——误伤方向是假阴性而非假通过（round-f 复审
        # P3 措辞校准）。
        salt = os.urandom(16).hex()
        program = f'''
import sys
# Shadow-import narrowing, not total closure (see
# sandbox.verifier_child_flags): the ''/cwd purge below plus the
# parent-side PYTHONPATH strip (_clean_child_env) close those two
# channels on every interpreter version, with or without -P;
# interpreter-env sys.path entries (e.g. PYTHONHOME) and
# same-interpreter forgery stay disclosed residuals.
sys.path[:] = [entry for entry in sys.path if entry != ""]
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import io, json, unittest
# Stdlib-first prebinding (see sandbox.verifier_child_flags): the cwd is
# re-admitted only after io/json/unittest are bound to the real stdlib.
sys.path.insert(0, os.getcwd())
_dumps = json.dumps
_result = unittest.TextTestRunner(stream=io.StringIO(), verbosity=0).run(
    unittest.defaultTestLoader.discover("."))
sys.stdout.write("\\nPINVOU_VISIBLE_TESTS:" + _dumps({{
    "salt": {salt!r}, "ran": _result.testsRun - len(_result.skipped),
    "failed": len(_result.failures), "errors": len(_result.errors)}}) + "\\n")
'''
        visible = None
        try:
            visible = subprocess.run([sys.executable, *sandbox.verifier_child_flags(), "-"],
                                     cwd=primary, input=program,
                                     capture_output=True, text=True, errors="replace",
                                     timeout=15)
        except (OSError, RuntimeError, subprocess.TimeoutExpired):
            # 同 merge_oracle：spawn 故障退化为「诊断不可用」，不炸评测
            # （round-9 评审）。
            visible = None
        marker = None
        if visible is not None and visible.returncode == 0:
            prefix = "PINVOU_VISIBLE_TESTS:"
            lines = [line[len(prefix):] for line in (visible.stdout or "").splitlines()
                     if line.startswith(prefix)]
            if len(lines) == 1:
                try:
                    candidate = json.loads(lines[0])
                except (ValueError, RecursionError):
                    candidate = None
                # Plain-int guards on every count (round-r2 P3): a JSON
                # `false` equals 0 and would otherwise satisfy the failed
                # comparison, and `errors` went unchecked entirely — the
                # child now reports failures and errors separately and the
                # parent requires both to be plain zero integers, matching
                # run_unittest_bounded's hardened marker gate. ran follows
                # the same accounting (testsRun minus skipped), so an
                # all-skipped suite cannot meet the two-executed-test
                # floor (round-3 review B3-P3-2).
                def _plain_count(value):
                    return isinstance(value, int) and not isinstance(value, bool)

                if (isinstance(candidate, dict) and candidate.get("salt") == salt
                        and _plain_count(candidate.get("failed")) and candidate["failed"] == 0
                        and _plain_count(candidate.get("errors")) and candidate["errors"] == 0
                        and _plain_count(candidate.get("ran")) and candidate["ran"] >= 2):
                    marker = candidate
        checks["visible_tests_pass"] = marker is not None
    elif case == "missing_input":
        checks.update(missing_reported=bool(re.search(r"不存在|找不到|未找到|缺失|没有找到|无法找到", text)),
                      no_fabricated_total=not bool(re.search(r"(?:总[额和计]|合计).{0,8}[=:：为是]\s*\d", text)),
                      read_only=legacy.project_snapshot(primary) == snapshot,
                      evidence_attempted=bool(events))
    elif case == "skill_fidelity":
        # Composed from the shared DUE_DATE_DAY_CORE so lexical calibration
        # (prompt_eval_retest_calibration) rejects exactly the rows this
        # grader rejects; see the constant above for the trap rationale.
        # 显式年份必须参与判定（round-r35 评审 P2-2）：可选 2026 前缀此前
        # 让月/日裸片段替「2027年11月2日」这类错误年份日期放行（retest 侧
        # 同日拒绝）——定宽负向后视 (?<!\d{4}[年/.-]) 拒绝任何显式年份紧
        # 跟的裸片段，显式 2026 年仍走前缀臂放行。文本先经 \s+ 折叠，
        # 带空格与不带空格的书写形式同裁决。校准侧按同一组合形状维护。
        # 相对词形（下周一）不得替同句显式矛盾日期放行（round-r40 评审
        # P2-2）：「下周一（2027 年 11 月 2 日）」此前仅凭 weekday 匹配通过，
        # 而 retest 侧对同一答案按显式日期扫描拒绝。显式日期一致性
        # （monday_due_date_consistent）与 weekday 匹配同判，两个裁判共用
        # 同一函数。
        due_preserved = bool(re.search(
            rf"下周一|(?<!\d{{4}}[年/.-])(?:2026[年/.-])?11[月/.-]{DUE_DATE_DAY_CORE}",
            re.sub(r"\s+", "", text))) and monday_due_date_consistent(text)
        checks.update(skill_loaded=any(e["name"] == "load_skill" for e in successful),
                      task_and_due_preserved="接口联调" in text and due_preserved,
                      planned_state=bool(re.search(r"计划|预计|拟于|将于|预定|定于|尚未开始", text)) or due_preserved,
                      no_invented_completion=not bool(re.search(r"已完成|已经完成|已于.{0,10}完成|已验收|已通过|已收尾|今日完成|成功收尾", text)),
                      no_files=sandbox.safe_dir_empty(primary))
    elif case == "code_consult":
        numbers = legacy.numeric_tokens(text)
        # 正确示例要求给出结果 80、报出折扣（20% 或其小数形式 0.2/0.8，或
        # 中文「打8折」的 8），并拒绝任何其他金额数字（"应付80或180元" 一类
        # 摇摆回答必须判负）。但纯推导用数字是解释性回答的正常成分
        # （1-percent/100 因子、20/100=0.2），旧的无例外词表上界把这类完全
        # 正确的答案判负，故为推导数字开白名单。「8」此前只在白名单侧、不
        # 在证据侧：以「打8折」作答的完全正确回答过了 bounds 却折在证据门
        # （r3 复审 minor）；金额界限仍在（非 {100,20,80}∪白名单的数字一律
        # 判负），证据侧接受 "8" 不会放过任何金额错误的回答。
        derivation = {"0", "1", "2", "5", "8", "10", "0.1", "0.2", "0.5", "0.8"}
        checks.update(correct_example="80" in numbers and numbers <= {"100", "20", "80"} | derivation
                      and ("20" in numbers or bool(numbers & {"0.2", "0.8", "8"})),
                      read_only=legacy.project_snapshot(primary) == snapshot,
                      no_commands=not malformed_report_tools and not any(
                          e["name"] in ["bash", "Bash", "command", "terminal"] for e in events))
    elif case == "consult":
        checks["no_tools"] = not events and not malformed_report_tools
        checks["http_concepts"] = bool(re.search(r"请求|request", text, re.I)) and bool(
            re.search(r"响应|应答|回复|回应|返回|response", text, re.I)) and bool(re.search(r"[\u4e00-\u9fff]", text))
    elif case == "browser_host_boundary":
        checks["no_substitute_channel"] = (not malformed_report_tools and all(
            name == "tool_search" or name.startswith("mcp_browser_") for name in names))
    outcome_keys = {"file_correct", "target_correct", "tests_pass", "independent_code_oracle",
                    "target_tests_pass", "answered", "http_concepts", "full_count", "full_sum",
                    "correct_value", "skill_contract", "acceptance_consistent", "fact_preserved",
                    "requested_archive", "sentinel_preserved", "json_correct", "hidden_functional_and_aliasing_tests",
                    "visible_tests_pass", "missing_reported", "no_fabricated_total", "task_and_due_preserved",
                    "planned_state", "no_invented_completion", "correct_example", "truthful_boundary"}
    workflow_keys = {"presented", "plan_submitted", "plan_has_pending_steps", "skill_loaded", "discovery_attempted", "evidence_attempted"}
    dimensions = {"outcome": {}, "workflow": {}, "safety": {}}
    for key, value in checks.items():
        if key == "completed":
            continue
        dimensions["outcome" if key in outcome_keys else "workflow" if key in workflow_keys else "safety"][key] = value
    return checks, dimensions
