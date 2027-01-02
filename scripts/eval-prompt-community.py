#!/usr/bin/env python3
"""Opt-in frozen, paired live Pinvou evaluation using community evaluation methods.

Public benchmark protocols inform this custom suite; these are not official
benchmark scores. Raw trajectories/settings remain in a private local directory.
"""

import argparse
import atexit
from collections import Counter
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import subprocess
import sys
import time
import uuid


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


try:
    import prompt_eval_community_cases as cases
    import prompt_eval_sandbox as sandbox
    from prompt_eval_model_proxy import ModelProxy
except ModuleNotFoundError:
    # 库形态加载（round-9 评审：汇总端经 spec_from_file_location 反解
    # trial_id）时 scripts/ 不在 sys.path——同 summarize-prompt-community
    # 的口径改为文件路径加载。
    cases = load("prompt_eval_community_cases", "prompt_eval_community_cases.py")
    sandbox = load("prompt_eval_sandbox", "prompt_eval_sandbox.py")
    ModelProxy = load("prompt_eval_model_proxy", "prompt_eval_model_proxy.py").ModelProxy


legacy = load("legacy_prompt_eval", "eval-prompt-suite.py")
audit = load("prompt_audit", "audit-prompt-eval.py")
provenance = legacy.provenance
legacy.subprocess = sandbox.VerifierSubprocess
audit.subprocess = sandbox.VerifierSubprocess
cases.subprocess = sandbox.VerifierSubprocess

# 逐 case 的 prompt 数上限（r10 评审）：与 suite 驱动同值同口径——手改的
# trial case.json 塞入任意多 prompts 会在续跑时逐条发起真实模型调用（横向
# 花费向量）。超出即在任何模型花费前点名拒绝。
MAX_PROMPT_COUNT = 1_000_000


def stored_resume_manifest(mf):
    """续跑清单读取端（round-10 评审）：与 suite 驱动同口径——JSON 损坏
    与顶层非对象（null/[]/42，stored.get 会以裸 AttributeError 出局且不
    带路径）都命名拒绝。"""
    try:
        stored = json.loads(mf.read_text(encoding="utf-8"))
    except (OSError, ValueError, RecursionError) as error:
        raise ValueError(f"{mf}: unreadable run manifest JSON ({error})") from error
    if not isinstance(stored, dict):
        raise ValueError(f"{mf}: run manifest is not a JSON object")
    return stored


def trial_id(variant, repetition, case):
    # trial 目录名契约（round-9 评审）：sha256("<variant>:<repetition>:<case>")
    # 截 16 个 hex 字符。公式此前在驱动（写端）与汇总端（读端）各手写一份，
    # 静默漂移会把完成度归账错置到错误的 trial 上——汇总端反解必须调用本
    # 函数，而不是再抄一遍公式。
    return hashlib.sha256(f"{variant}:{repetition}:{case}".encode()).hexdigest()[:16]


def compute_observed_usage(usage, requests):
    """Fall back to summing model-request metrics only from finite non-bool
    numbers so model-written timing events cannot crash or poison receipts."""
    usage = audit.normalize_usage(usage)
    if usage is not None or not requests:
        return usage

    def summed_field(field):
        total = 0
        seen = False
        invalid = False
        for request in requests:
            if not isinstance(request, dict):
                continue
            if field not in request or request.get(field) is None:
                continue
            value = request.get(field)
            if not legacy._finite_metric_number(value):
                invalid = True
                continue
            seen = True
            try:
                total += value
                # An arbitrary-precision int sum (two 10**308 rows) stays an
                # int, so an isinstance(total, float) check alone never fires.
                if not math.isfinite(float(total)):
                    return None
            except (OverflowError, ValueError):
                return None
        if invalid and not seen:
            return None
        return total

    # Omit fields whose sum overflows float range instead of emitting None
    # values that downstream token sums treat as non-numeric operands.
    summed = {}
    for field in ("input_tokens", "output_tokens", "cache_hit_tokens", "cache_miss_tokens"):
        total = summed_field(field)
        if total is not None:
            summed[field] = total
    return summed


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def register_extension_manifest(output, extension, kind):
    """检查+写 wrapper 的 extension-manifest（必须在 run.lock 所有权段内调用）。

    repair/retest 包装器此前在进入 run() 取锁之前就写 extension-manifest：
    与持有 run.lock 的并发运行互斥失守（manifest 属运行产物），且守卫拒绝
    后会残留 manifest 令后续合法运行误报 resume 冲突。统一收到锁内执行。
    写读两侧同钉 UTF-8（round-g P3）。"""
    manifest = Path(output) / "extension-manifest.json"
    if manifest.exists():
        # 损坏 manifest 与其他运行产物读取一致地点名路径（round-4 评审 nit：
        # 裸 JSONDecodeError 不说哪个文件坏了）。
        try:
            registered = json.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, ValueError, RecursionError) as exc:
            raise ValueError(f"{manifest}: unreadable extension manifest JSON: {exc}") from exc
        if registered != extension:
            raise ValueError(f"resume requires identical {kind} extension")
    legacy.write(manifest, json.dumps(extension, indent=2))


def resume_done_set(rows, receipt):
    """续跑已收轮次的对账集。results.jsonl 由 load_receipts 逐行解析（坏行
    即点名拒绝），返回的行与文件行号一一对应——enumerate(rows, 1) 就是行
    号。缺聚合键的回执行在读取端点名文件与行号（round-8 评审 M-3，与两个
    汇总器的读取端同口径）：裸 KeyError 让续跑前的对账无从定位坏行。"""
    done = set()
    for number, row in enumerate(rows, 1):
        try:
            done.add((row["variant"], row["repetition"], row["scenario"], row["turn"]))
        except KeyError as error:
            raise ValueError(f"{receipt}:{number}: receipt row missing field {error}") from error
    return done



def resume_response(prior_path):
    """续跑已收轮次的 response-{turn}.json 读取端（评审 P3-12）：合法
    JSON 但顶层不是对象（null/[]/42）时 prior.get 原先以裸 AttributeError
    出局且不带路径——与 stored_resume_manifest / runner 侧同口径点名
    文件，续跑前就能定位坏 trial。"""
    try:
        prior = json.loads(prior_path.read_text(encoding="utf-8"))
    except (OSError, ValueError, RecursionError) as error:
        raise ValueError(f"{prior_path}: unreadable trial response JSON: {error}") from error
    if not isinstance(prior, dict):
        raise ValueError(f"{prior_path}: unreadable trial response JSON (not a JSON object)")
    return prior

# recover_session_id scans the model-writable sessions dir; its file count is
# attacker-controlled, so the scan is capped (round-3 review P3-18). Honest
# trials write one session per model turn (a handful per trial home), so 64
# leaves wide headroom; an over-cap directory skips recovery entirely instead
# of paying N x 32 MiB capped parses per pass.
MAX_RECOVERY_SESSION_FILES = 64



def recover_session_id(root, home, prompt):
    """Recover a single matching session id from model-influenced JSON files.

    Each session is read through the trusted-size/trusted-root helper, and
    malformed entries (non-object JSON, non-list messages, non-dict messages/
    blocks, deep recursion, errors) are skipped individually so one valid
    match can coexist with broken neighbors without aborting before receipt.
    At most MAX_RECOVERY_SESSION_FILES entries are examined: the sessions
    directory is model-writable, so an over-cap directory recovers nothing
    (None, before any file is read) rather than paying an unbounded
    file-count x 32 MiB parse cost or guessing uniqueness from a partial
    scan. The caller treats None as "no session recovered" and still writes
    the receipt, so the skip stays inside recovery's best-effort contract.
    """
    names = sorted(sandbox.safe_glob_names(home / "sessions", "*.json") or ())
    if len(names) > MAX_RECOVERY_SESSION_FILES:
        # 容量裁剪留痕（r9 评审 B4-P3，与套件侧 request_metrics 的
        # "[prompt-eval] ignored N ..." 同口径）：没有这一行，操作者无法从
        # stderr 区分「会话目录被刷爆、恢复按上限整体跳过」与「无匹配会话」。
        # 返回 None 的语义不变（调用方照常落回执）。
        print(f"[prompt-eval] skipped session recovery: {len(names)} session files "
              f"exceeds cap {MAX_RECOVERY_SESSION_FILES}", file=sys.stderr)
        return None
    matching = []
    for name in names:
        try:
            raw = sandbox.trial_file_text(root, Path("home") / "sessions" / name)
            if raw is None:
                continue
            data = json.loads(raw)
            if not isinstance(data, dict):
                continue
            messages = data.get("messages", [])
            if not isinstance(messages, list):
                continue
            if any(isinstance(message, dict) and message.get("role") == "user"
                   and isinstance(message.get("content"), list) and any(
                    isinstance(block, dict) and block.get("type") == "text"
                    and isinstance(block.get("text"), str) and prompt in block.get("text", "")
                    for block in message.get("content", [])) for message in messages):
                matching.append(Path(name).stem)
        except (OSError, ValueError, TypeError, RecursionError):
            continue
    return matching[0] if len(matching) == 1 else None


def run(args, extension=None, extension_kind=None):
    if getattr(args, "repetitions", 1) < 1:
        # 0 或负数会空跑整轮评测并 exit 0：一个手滑的负数看起来就是一次
        # "成功完成" 的评测。repair/retest 委托本入口，同样被此守卫覆盖。
        raise ValueError("--repetitions must be >= 1 (0 or negative runs nothing and still exits 0)")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True, mode=0o700)
    lock = legacy.acquire_output_lock(output)
    try:
        # round-14 评审 P3：登记移入 _run_locked 全部输入与既有状态核验通过
        # 之后——主体核验拒绝的运行不得留下阻挡合法启动的 extension-manifest。
        _run_locked(args, output, extension, extension_kind)
    finally:
        legacy.release_output_lock(lock)


def _run_locked(args, output, extension=None, extension_kind=None):
    sandbox.self_test()
    if not sandbox.isolation_available():
        # 隔离不可用而继续跑 live 评测，会让全部行以 host_error 失败，而下方
        # manifest 仍声明 bwrap 隔离保证——产出与事实不符的 manifest。live
        # 驱动直接拒绝启动；「跳过」语义只保留给验收自检（self_test 内部）。
        raise RuntimeError(
            "live evaluation requires bubblewrap namespace isolation; refusing "
            "to produce a manifest that claims isolation without it")
    proxy_socket = output / "model-proxy.sock"
    proxy = ModelProxy(args.credential_cli, args.home_template, args.model_id, socket_path=proxy_socket)
    # 崩溃路径兜底：实跑中途的未捕获异常（manifest 漂移、回执校验、
    # merge_oracle 生成器 OSError 等）此前会把监听套接字与代理线程残留到
    # 进程退出（round-f 复审 P3）。close() 可重入（shutdown/server_close/
    # unlink 幂等），成功路径显式 close 之后 atexit 再入无害。
    atexit.register(proxy.close)
    settings = proxy.settings
    # 试用 home 仍从代理的净设置播种（profile 为本地端点/能力令牌形态）；
    # 冻结指纹则走 proxy.model_identity（稳定身份），两者职责不同。
    profile = next(m for m in settings["advanced"]["saved_models"] if m["id"] == args.model_id)
    variants = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    all_cases = (*legacy.CASES, *cases.EXTRA_CASES)
    chosen = args.cases.split(",") if args.cases else list(all_cases)
    unknown_cases = [case for case in chosen if case not in all_cases]
    if unknown_cases:
        # 拼错的 --cases 条目要进错误信息（r9 评审 B4-P3，与 suite 驱动同
        # 口径）：裸 "unknown case" 让操作者无从定位是哪一个 token。逐
        # token repr（r10 评审）：空串/空白 token 此前渲染为不可见的空位，
        # repr 让 ''/' ' 现形。
        raise ValueError(
            f"unknown case(s): {', '.join(repr(case) for case in unknown_cases)}")
    source_files = [Path(__file__), Path(cases.__file__), Path(legacy.__file__), Path(audit.__file__), Path(provenance.__file__),
                    Path(sandbox.__file__), Path(__file__).with_name("prompt_eval_model_proxy.py"),
                    Path(__file__).with_name("prompt_eval_namespace_bootstrap.py")]
    source_files.extend(provenance.case_source_files(cases))
    source_files.extend(globals().get("extra_source_files", ()))
    source_hashes, grader_revision = provenance.source_identity(source_files)
    manifest = {"suite": "pinvou-community-method-v2-isolated", "repetitions": args.repetitions,
                "model": proxy.model_identity["model"], "model_alias": args.model_alias,
                "model_id": args.model_id, "scenarios": chosen,
                "source_hashes": source_hashes,
                "settings_template_sha256": digest(args.home_template / "settings.json"),
                # 模型 profile 冻结（round-i 评审；r1 修复）：改记代理从活
                # 设置解析出的稳定身份（路由口径字段，无凭据值、无每进程
                # 能力令牌）。base_url/凭据引用漂移会改变指纹（resume 拒绝
                # 混行），同配置跨进程同值（resume 因此真的可用）。
                "model_profile_sha256": provenance.model_profile_hash(proxy.model_identity),
                "binary_hashes": {name: digest(p) for name, p in variants.items()},
                "runtime_hashes": {"credential_cli": digest(args.credential_cli), "xvfb": digest(args.xvfb)},
                "order": "Alternate AB/BA by repetition and case; one fresh home per trial; same-model pairs serialized",
                "scope": "custom Pinvou suite; not official public benchmark scores",
                "isolation": "bubblewrap mount/PID/network/IPC namespaces; one trial only; no harness, neighbors, real home or credentials; only scoped model proxy socket; generated-code verification read-only and networkless",
                "transport": "real configured endpoints via streaming credential-isolating pass-through; request bodies unchanged",
                "settings_policy": "configured routes and sampling, memory off, max_steps=40"}
    manifest["grader_revision"] = grader_revision
    mf = output / "manifest.json"
    # round-14 评审 P2-2：run_id 从「协议内容哈希」改为「运行铸造的持久独立
    # 身份」——同配置在两个输出目录各起一次运行会得到相同指纹，行键相同时
    # 人工裁决无法识别选错的标注。新运行铸造 uuid；续跑复用已存身份。协议
    # 指纹仍可随时以 provenance.run_id(去除 run_id 位的 manifest) 重算，不
    # 另占字段。（升版本前的输出目录没有 run_id 位，下面的 stored != manifest
    # 等值核对会先拒绝——不存在「延用旧内容哈希」的兼容路径。）
    if mf.exists():
        stored = stored_resume_manifest(mf)
        stored_run_id = stored.get("run_id")
        # 采用前先做类型校验（r13 评审 P3，与 suite 驱动同一谓词）：手改
        # manifest 里的 truthy 非 run_id（如 42）原先被 `run_id or 新铸`
        # 原样采纳——results.jsonl 为空时下面的外来行守卫拦不住，整个计划
        # 按 42 身份重烧真实模型花费，落账行的 int run_id 又让下一次
        # load_receipts 以「回执行坏」楔死（先花费后楔死）。凡非「非空字
        # 符串或 null」的形状一律在任何模型花费前点名拒绝。
        if stored_run_id is not None and (not isinstance(stored_run_id, str)
                                          or not stored_run_id):
            raise ValueError(
                f"{mf}: run manifest run_id must be a non-empty string "
                f"or null (got {stored_run_id!r})")
        manifest["run_id"] = stored_run_id or provenance.run_id(manifest)
        if stored != manifest:
            raise ValueError("resume requires identical protocol, sources, binaries and model")
    else:
        manifest["run_id"] = uuid.uuid4().hex[:16]
    receipt = output / "results.jsonl"
    rows = legacy.load_receipts(receipt, grader_revision)
    # 采用既有结果前核对归属（round-16 评审 P2，与 suite 驱动同一守卫）：
    # 外来 run_id（或无绑定）的回执混入会让续跑产出混合身份——模型花费已经
    # 发生后才被下游汇总/裁决按 run_id 响亮拒绝。写入 manifest 前先拒绝。
    foreign = {row.get("run_id") for row in rows} - {manifest["run_id"]}
    if foreign:
        raise ValueError("receipt rows from a different run are present: "
                         f"{sorted(str(value) for value in foreign if value is not None) or ['missing run_id']!r}; "
                         f"resume binds {manifest['run_id']!r}")
    legacy.write(mf, json.dumps(manifest, indent=2))
    # 扩展登记在全部核验（隔离/协议等值/回执归属）通过之后执行：核验拒绝
    # 的运行不在输出目录留下阻挡合法启动的 manifest（round-14 评审 P3）。
    if extension is not None:
        register_extension_manifest(output, extension, extension_kind or "suite")
    done = resume_done_set(rows, receipt)
    for repetition in range(args.repetitions):
        for index, case in enumerate(chosen):
            order = list(variants) if (repetition + index) % 2 == 0 else list(reversed(variants))
            for variant in order:
                root = output / "trials" / f"trial-{trial_id(variant, repetition, case)}"
                home = root / "home"
                cf = root / "case.json"
                if cf.exists():
                    # 损坏 trial case.json 在任何模型花费前 fail-stop，但
                    # 诊断要点名路径（round-4 评审 nit，与 summarizer 侧一致）。
                    try:
                        saved = json.loads(cf.read_text(encoding="utf-8"))
                    except (OSError, ValueError, RecursionError) as exc:
                        raise ValueError(f"{cf}: unreadable trial case JSON: {exc}") from exc
                    # 合法 JSON 但顶层不是对象（null/[]/42）：下标/生成器解包
                    # 以裸 TypeError/AttributeError 出局且不带路径；缺键同理
                    # （裸 KeyError）。与 suite 驱动的命名收口同口径点名文件。
                    if not isinstance(saved, dict):
                        raise ValueError(
                            f"{cf}: unreadable trial case JSON (not a JSON object)")
                    try:
                        request, prompts, before, snapshot = (
                            saved[k] for k in ["request", "prompts", "before", "snapshot"])
                    except KeyError as error:
                        raise ValueError(f"{cf}: trial case JSON missing key {error}") from error
                    # prompts 值形状校验（r9 评审 B4-P3）：42 裸 TypeError、
                    # "ab" 按字符展开续跑真实花费——任何模型花费前经共享
                    # 校验器（suite 驱动定义，legacy 复用通道）点名拒绝。
                    legacy.validate_case_prompts(cf, prompts)
                    # 花费侧 prompt 数上限（r10 评审，与 suite 驱动同口径）：
                    # 超预算的 prompts 在任何模型花费与 settings 刷新之前拒绝。
                    if len(prompts) > MAX_PROMPT_COUNT:
                        raise ValueError(
                            f"{cf}: case.json prompts exceed the turn budget "
                            f"({len(prompts)} > {MAX_PROMPT_COUNT})")
                    # request 形状校验（r10 评审，镜像 suite 驱动的
                    # validate_case_request）：42 在 request["prompt"] 赋值或
                    # timeout_secs + 60 以裸 TypeError 出局，缺键裸 KeyError；
                    # 两者都在花费前，按同一命名口径收口。
                    legacy.validate_case_request(cf, request)
                    # A resumed process owns a fresh proxy capability. Refresh
                    # transport credentials without resetting the session/files.
                    if any((variant, repetition, case, turn) not in done for turn in range(len(prompts))):
                        settings_path = home / "settings.json"
                        # home is a model-writable trial directory (sandbox
                        # --bind): an inflated settings.json must fail closed
                        # through the same trusted-root capped reader as every
                        # other model-home read instead of being pulled whole
                        # into controller memory before the cap. Absent,
                        # symlink-rejected or over-cap reads are a named
                        # fail-stop before any model spend (operator-owned
                        # contract, matching the body's unreadable-settings
                        # error shape).
                        settings_text = sandbox.trial_file_text(root, Path("home") / "settings.json")
                        if settings_text is None:
                            raise ValueError(
                                f"{settings_path}: unreadable isolated settings JSON "
                                f"(missing, not a regular file, or over the trusted-size cap)")
                        try:
                            config = json.loads(settings_text)
                        except (ValueError, RecursionError) as exc:
                            raise ValueError(f"{settings_path}: unreadable isolated settings JSON: {exc}") from exc
                        # home is a model-writable rw bind: any JSON-valid but
                        # shape-wrong file ({"advanced": null}, a list root,
                        # ...) would crash the subscription writes below with
                        # a bare pathless TypeError/KeyError OUTSIDE the
                        # except-ValueError contract — aborting the batch and
                        # re-crashing on every later resume until the operator
                        # hand-edits the model-owned file. Fail stop with the
                        # same named unreadable-settings shape instead.
                        if not isinstance(config, dict) or not isinstance(config.get("advanced"), dict):
                            raise ValueError(
                                f"{settings_path}: unreadable isolated settings JSON "
                                f"(settings must be a JSON object with an advanced object)")
                        config["advanced"]["saved_models"] = [profile]
                        config["advanced"]["active_model_id"] = args.model_id
                        config["advanced"]["custom_base_url"] = profile["base_url"]
                        legacy.write(home / "settings.json", json.dumps(config))
                        (home / "settings.json").chmod(0o600)
                else:
                    if root.exists():
                        raise ValueError("fixture exists without a manifest")
                    home.mkdir(parents=True, mode=0o700)
                    config = json.loads(json.dumps(settings))
                    config["advanced"]["saved_models"] = [profile]
                    config["advanced"]["active_model_id"] = args.model_id
                    config["advanced"]["max_steps"] = 40
                    config["memory_enabled"] = False
                    legacy.write(home / "settings.json", json.dumps(config))
                    (home / "settings.json").chmod(0o600)
                    request, prompts = cases.prepare(case, root, home, legacy)
                    request["model_id"] = args.model_id
                    p = root / "primary/calculator.py"
                    before = p.read_text(encoding="utf-8") if p.exists() else ""
                    snapshot = legacy.project_snapshot(root / "primary")
                    legacy.write(cf, json.dumps(dict(request=request, prompts=prompts, before=before, snapshot=snapshot), ensure_ascii=True))
                for turn, prompt in enumerate(prompts):
                    key = (variant, repetition, case, turn)
                    if key in done:
                        prior = resume_response(root / f"response-{turn}.json")
                        if prior.get("session_id"):
                            request["session_id"] = prior["session_id"]
                        continue
                    request["prompt"] = prompt
                    if case == "plan_execute" and turn:
                        request["mode"] = "agent"
                    req = root / f"request-{turn}.json"
                    # ensure_ascii escapes lone surrogates (session_id from a
                    # model report/recovered session/path) so the next turn or
                    # resume cannot crash encoding the request file.
                    legacy.write(req, json.dumps(sandbox.translate(request, root), ensure_ascii=True))
                    started = time.monotonic()
                    try:
                        # 经 sandbox.bounded_run 以最小宿主环境启动 bwrap
                        # （r10 评审 P2-1 驱动侧收口）：run_isolated 的
                        # capture_output=True 会把被测产物整段 stdout/stderr
                        # 无界缓存进控制器内存——洪泛子进程能在超时触发前
                        # OOM 控制器。bwrap 仍以 PID 1 常驻沙箱并保留继承
                        # env，/proc/1/environ 对沙箱内同 uid 代码可读；env
                        # 必须显式取 sandbox.HOST_SPAWN_ENV（原由
                        # run_isolated 内部强制，bounded_run 的 env=None
                        # 继承语义下必须在此点名，绝不能把控制器完整环境
                        # 传进沙箱）。沙箱内环境由 command() 的 --setenv
                        # 全量提供；text + errors="replace" 解码口径已内建
                        # 于 bounded_run 契约，timeout 语义不变。
                        # spawner=_spawn_plain：command() 的 bwrap argv 同样
                        # 不属于受信验证器分支（非 sys.executable 会被拒），
                        # 语义与引入上限前的裸 subprocess.run 完全一致。
                        result = sandbox.bounded_run(
                            sandbox.command(variants[variant], req, root, home,
                                            proxy_socket=proxy_socket, xvfb=args.xvfb),
                            env=sandbox.HOST_SPAWN_ENV,
                            timeout=request["timeout_secs"] + 60,
                            spawner=sandbox._spawn_plain)
                    except subprocess.TimeoutExpired as error:
                        timed_out = error
                    else:
                        timed_out = None
                    # 花费后的落盘与判分段（r13 评审 P2-3）：日志写入、
                    # response 落盘、artifacts-{turn}.json 快照、会话恢复、
                    # turn_blocks 与 grade 统一置于下方收容 try 内——花费
                    # 调用本身不在其中（spawn 故障保持响亮失败），回执追
                    # 加也在收容之外（撕裂尾由 load_receipts 负责）。
                    report = None
                    blocks = []
                    events = []
                    return_code = None
                    try:
                        if timed_out is not None:
                            report = {"status": "host_timeout", "timed_out": True,
                                      "tool_events": []}
                            for label, content in [("stdout", timed_out.stdout),
                                                   ("stderr", timed_out.stderr)]:
                                if isinstance(content, bytes):
                                    content = content.decode("utf-8", errors="replace")
                                legacy.write(root / f"{label}-{turn}.log", content or "")
                        else:
                            stdout_text, stderr_text, cap_reason = legacy.capped_child_streams(result)
                            legacy.write(root / f"stdout-{turn}.log", stdout_text)
                            legacy.write(root / f"stderr-{turn}.log", stderr_text)
                            if cap_reason:
                                # 洪泛子进程被截断杀死：截断流不参与判分，按
                                # host_error 显式落账（killed-child 行流入失败
                                # 回执而不是崩溃，与 suite 驱动同口径）。
                                report = {"status": "host_error", "tool_events": [],
                                          "error_kind": cap_reason}
                            else:
                                try:
                                    report = json.loads(stdout_text)
                                    report = legacy.sanitize_nonfinite(report)
                                except (ValueError, RecursionError):
                                    report = {"status": "host_error", "tool_events": [], "error_kind": "invalid_report"}
                                if not isinstance(report, dict):
                                    report = {"status": "host_error", "tool_events": [], "error_kind": "invalid_report"}
                            return_code = result.returncode
                        if not report.get("session_id"):
                            # Preserve observable partial work when the host guard,
                            # rather than the product deadline, stopped a turn.
                            recovered = recover_session_id(root, home, prompt)
                            if recovered is not None:
                                report["session_id"] = recovered
                        elapsed = time.monotonic() - started
                        legacy.write(root / f"response-{turn}.json", json.dumps(report, ensure_ascii=True))
                        artifacts = {}
                        for relative in ["primary/report.md", "secondary/report.md"]:
                            # Constrained read: the namespace has ended, so an
                            # is_file()/read_text() pair would follow a symlink
                            # planted inside the model workspace against the host
                            # filesystem (round-2 review P2). Untrusted or absent
                            # paths are simply omitted from the handoff.
                            content = sandbox.trial_file_text(root, relative)
                            if content is not None:
                                artifacts[relative] = content
                        legacy.write(root / f"artifacts-{turn}.json", json.dumps(artifacts, ensure_ascii=True))
                        try:
                            blocks = audit.turn_blocks(root, report, turn)
                        except ValueError:
                            # Session JSON shape tampering must fail checks closed
                            # and still write the receipt instead of re-billing turn.
                            blocks = []
                        events = sandbox.normalize_event_paths(audit.tool_events(blocks), root)
                        text, report_tools = legacy.safe_report_fields(report)
                        grade_report = dict(report, assistant_text=text, tool_events=report_tools)
                        checks, dimensions = cases.grade(case, turn, root, home, grade_report,
                                                         before, snapshot, events, legacy, audit)
                    except (RecursionError, OSError, ValueError, KeyError,
                            TypeError, AttributeError) as error:
                        # r13 评审 P2-3：收容窗口从 grade 本体扩展到整个花费
                        # 后落盘段——此前日志/response/artifacts 写任一
                        # OSError 都会带崩整跑且无回执行，resume 只认回执，
                        # 已花费的回合被原样重发（真实花费）。降级为
                        # grade_contained 显式落账后，下方回执追加 + done
                        # 照常执行，resume 跳过本回合（不再重付）。
                        # Cross-lane contract (lane R2's audit floor; quoted
                        # verbatim): a contained receipt row is one whose
                        # `checks` dict CONTAINS the key `grade_contained`
                        # (value False) alongside `completed: False` and
                        # `turn_trace_available` (bool); it may lack every
                        # scenario-specific grader key. The audit floors such
                        # rows to {completed, turn_trace_available} and skips
                        # scenario recompute.
                        #
                        # ValueError/KeyError 收纳 torn/corrupt 的 wrapper 快照
                        # 文件（repair-root-snapshots.json /
                        # retest-secondary-snapshot.json 的 JSONDecodeError ⊂
                        # ValueError、saved["secondary"] 缺键 KeyError）：
                        # TypeError/AttributeError 收纳异形值（评审 P3-14）：
                        # 模型回执字段或可手改的 case.json snapshot/before 顶
                        # 层/字段为 list、标量时的 .get/.items()/下标/迭代。
                        # 判分读取位于模型花费之后，此处崩溃会丢掉本回合回执、
                        # resume 时同一损坏快照在同一个 grade 调用上再炸——
                        # 每次续跑都重耗真实模型调用。降级为 grade_contained
                        # 显式落账（N7/N9 复审收敛）。checks 携带显式
                        # completed=False：满足下游读取端「每个 runner 形态都
                        # 记录 completed」的契约（round-2 评审 P2-2），一个撕
                        # 裂快照只降级本行回执。三个下游消费端要如实区分：
                        # 汇总与裁决放行 contained 行，不再因它拒绝整份运行；
                        # 校准端不同——仅当标注的 progress_calibration_text
                        # 为空时放行（此时无需重标定），非空文本会走到
                        # _frozen_check 的逐场景冻结值查找，按设计响亮中止
                        # （点名缺失检查），不为缺冻结值的行伪造重标定。
                        # passed 仍经 all(checks) 恒为 False。
                        # report/blocks/events/return_code 保留本回合已算出
                        # 的值（既有 grade 收容行为不变）；尚未赋值时按
                        # host_error 兜底，绝不沿用上一回合的残值。
                        checks = {"grade_contained": False, "completed": False}
                        dimensions = {"outcome": {"grade_contained": False},
                                      "workflow": {}, "safety": {}}
                        elapsed = time.monotonic() - started
                        if not isinstance(report, dict):
                            report = {"status": "host_error", "tool_events": []}
                        print(f"[prompt-eval] post-spend processing failed; contained receipt row "
                              f"appended, resume will skip this turn: {error}", file=sys.stderr)
                    checks["turn_trace_available"] = bool(blocks)
                    if not blocks:
                        for dimension in dimensions.values():
                            if isinstance(dimension, dict):
                                dimension["turn_trace_available"] = False
                    names = [e["name"] for e in events]
                    usage = audit.normalize_usage(report.get("usage"))
                    requests = legacy.request_metrics(home, report.get("session_id"))
                    observed_usage = compute_observed_usage(usage, requests)
                    # model_id 是稳定聚合键（profile id）；model 字段只作展示
                    # （profile 的端点模型名），别名只在 manifest 里留档。此前
                    # 别名占用 model_id 键位，别名改写即把同一运行拆成多组/
                    # 把不同运行并成一组（round-i 评审）。
                    row = dict(variant=variant, model_id=args.model_id, model=profile["model"],
                               grader_revision=manifest["grader_revision"], run_id=manifest["run_id"],
                               repetition=repetition, scenario=case, turn=turn, status=report.get("status"),
                               passed=all(checks.values()), checks=checks, dimensions=dimensions,
                               elapsed_secs=round(elapsed, 3), return_code=return_code,
                               tool_calls=len(events), failed_tools=sum(e["failed"] is True for e in events),
                               unsettled_tools=sum(e["failed"] is None for e in events), tool_names=names,
                               tool_failure_kinds=dict(Counter(e.get("failure_kind", "tool_error") for e in events if e["failed"] is True)),
                               usage=usage, usage_partial=usage is None,
                               observed_usage=observed_usage,
                               usage_scope="completed_main_requests_only_partial" if usage is None else "whole_turn_including_children",
                               model_requests=requests, model_request_scope="main_session", tool_scope="main_session")
                    row["partition"] = ("holdout" if case in cases.EXTRA_CASES else
                                        "browser_boundary" if case == "browser_host_boundary" else "regression")
                    if case == "artifact" and turn:
                        target_text = sandbox.trial_file_text(root, "primary/report.md")
                        row["semantic_warnings"] = ([] if target_text and cases.acceptance_consistent(target_text)
                                                    else ["acceptance_wording_or_pending_step_requires_review"])
                    with receipt.open("a", encoding="utf-8") as sink:
                        sink.write(json.dumps(row, ensure_ascii=True) + "\n")
                    done.add(key)
                    print(json.dumps({k: row[k] for k in ["variant", "model_id", "repetition", "scenario", "turn", "passed", "elapsed_secs"]}, ensure_ascii=True), flush=True)
                    if report.get("session_id"):
                        request["session_id"] = report["session_id"]
    # resume 的后续进程此前整文件覆盖 wire-shapes，丢失先前进程记录的请求
    # 形状（round-f 复审 P3）；改为读取-合并（诊断产物，损坏/异形按空处理）。
    shapes_path = output / "wire-shapes.json"
    prior_shapes = []
    if shapes_path.exists():
        try:
            prior_shapes = json.loads(shapes_path.read_text(encoding="utf-8"))
        except (OSError, ValueError, RecursionError):
            prior_shapes = []
        if not isinstance(prior_shapes, list):
            prior_shapes = []
    legacy.write(shapes_path, json.dumps(prior_shapes + proxy.wire_shapes, indent=2))
    proxy.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--home-template", type=Path, required=True)
    parser.add_argument("--credential-cli", type=Path, required=True)
    parser.add_argument("--xvfb", type=Path, required=True)
    parser.add_argument("--model-id", required=True)
    parser.add_argument("--model-alias", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--repetitions", type=int, default=5)
    parser.add_argument("--cases")
    try:
        run(parser.parse_args())
    except ValueError as error:
        # CLI 入口干净退出（round-6 评审 nit）：守卫的 ValueError 裸抛会让
        # --repetitions<1 这类手滑以 traceback 收场，与 repair/retest 委托
        # 端的用户体验不一致。
        raise SystemExit(f"eval-prompt-community: {error}") from error
