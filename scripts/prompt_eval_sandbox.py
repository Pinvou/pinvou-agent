"""Linux evaluation namespace: expose one trial, never harness or neighboring data."""

import json
import atexit
import fnmatch
from functools import lru_cache
import locale
import math
import os
from pathlib import Path
import random
import secrets
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace


VISIBLE_ROOT = "/work/trial"
VISIBLE_AGENT = "/opt/pinvou-eval/agent"
MAX_TRIAL_FILE_BYTES = 32 * 1024 * 1024
UNITTEST_MARKER = "PINVOU_UNITTEST:"
ORACLE_MARKER = "PINVOU_ORACLE:"

# bwrap 常驻沙箱成为 PID 1 且保留其继承环境；--clearenv 只净化 exec 出来的
# 子进程。若以控制器进程的完整环境启动 bwrap，沙箱内的同 uid 代码可经
# /proc/1/environ 原样读出全部宿主变量——宿主环境中的任何凭据都会泄漏。
# bwrap 自身由绝对路径调用、不需要宿主环境；沙箱内环境完全由 --setenv
# 提供。因此所有 bwrap 生成必须经 run_isolated() 以这份最小宿主环境启动。
HOST_SPAWN_ENV = {"PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"}

# Verifier children execute model-owned code for up to ``timeout`` seconds;
# capture_output=True used to buffer their entire stdout/stderr in parent
# memory with no ceiling — seal-B1 measured ~2.2 GiB/s of parent RSS under
# flood, so the 10-15 s verdict timeouts never fire: OOM kills the
# controller first and the receipt is lost (resume re-spends real model
# calls; round-r7 P2-1, extending the proven round-r9 extra_api cap to the
# verdict lanes). The capture is now drained by reader threads and
# hard-capped at this many bytes PER STREAM, mirroring the trusted-size
# posture of MAX_TRIAL_FILE_BYTES for model-writable files; on exceed the
# reader drops its pipe end so the flooding child dies on its next write
# (EPIPE), and the run fails closed with the named reason below.
MAX_CHILD_CAPTURE_BYTES = 8 * 1024 * 1024
_CHILD_CAPTURE_EXCEEDED = "child_output_exceeded_capture_cap"
_CHILD_CAPTURE_NOTE = (
    "[eval-ns] child output exceeded the per-stream capture cap "
    "(child_output_exceeded_capture_cap); the truncated streams are "
    "treated as unverified and every consumer must fail closed")
_GRANDCHILD_HELD_NOTE = (
    "[eval-ns] captured evidence is partial ({streams}): a grandchild "
    "still holds the pipe write end(s), so the readers never saw EOF "
    "within the drain join window (grandchild_held_pipe)")


def _spawn_plain(argv, **kwargs):
    # Resolved through the module attribute at call time so patches of
    # sandbox.subprocess.run (the established run_isolated patch shape)
    # keep working.
    return subprocess.run(argv, **kwargs)


def bounded_run(argv, *, cwd=None, env=None, timeout=None, input_text=None,
                capture_cap=MAX_CHILD_CAPTURE_BYTES, spawner=None):
    """Shared capped runner: sandboxed routing, per-stream capture ceiling.

    The child's stdout/stderr are real pipes drained by reader threads that
    keep at most ``capture_cap`` bytes per stream (MAX_CHILD_CAPTURE_BYTES
    default); on exceed a reader closes its end so the flooding child fails
    on its next write (EPIPE / BrokenPipeError) and the run returns well
    inside the wall-clock timeout instead of buffering GiBs (round-r7
    P2-1 — the verdict lanes previously buffered unboundedly, and OOM
    pre-empted every timeout).

    Fail-closed shape on exceed (the lanes' chosen shared shape): the
    returned result carries ``capture_exceeded=True`` and
    ``capture_reason=_CHILD_CAPTURE_EXCEEDED``, the returncode is forced
    nonzero (a child's own nonzero exit is kept), and one controller note
    naming the reason is appended to the returned stderr — the channel the
    model lane persists to stderr-<turn>.log next to the receipts, while
    the verdict lanes grade the run as a child failure through their
    existing ``returncode != 0`` check. Raising was rejected: the community
    driver handles only TimeoutExpired, so an exception would abort the
    turn before a receipt append — the exact re-spend harm class this cap
    exists to prevent. The truncated streams must never be trusted for
    verdicts.

    Everything else keeps the proven extra_api._run_bounded semantics this
    implementation is ported from: the sandboxed routing of
    VerifierSubprocess.run by default (``spawner`` overrides it —
    run_isolated passes the plain host spawn so bwrap itself is the final
    process), the wall-clock ``timeout`` (subprocess.TimeoutExpired still
    raises, now carrying the bytes drained before the raise as its
    stdout/stderr payload so the drivers' host-timeout logs keep the
    child's real partial evidence — round-r8 P3), the returncode, and
    every spawn fault (OSError, RuntimeError, subprocess.SubprocessError)
    propagates unchanged. Residual (round-r13/r14 P3): a grandchild that
    inherited the pipe write end(s) keeps them open past the drain join
    window on either a timeout or a normal child exit, so the output for
    such a stream is only what was drained before that deadline — it may
    be empty — a grandchild_held_pipe note marks it partial on stderr
    (the TimeoutExpired stderr payload on timeout, or the returned stderr
    on normal exit), and the parked reader's fd and daemon thread stay
    blocked until the grandchild exits. ``input_text`` rides
    the child's stdin FIRST LINE (the salt protocol's only secret
    channel). The drained bytes decode with the same
    preferred-encoding/replace pairing that ``text=True, errors="replace"``
    used before the cap existed. In production the spawner leaves
    ``result.stdout`` empty because the streams are parent-held pipe fds
    rather than PIPE; fault-injection test doubles that return their own
    captured stdout keep theirs.

    Returns a namespace with ``args`` (CompletedProcess-compatible),
    ``returncode``, ``stdout``, ``stderr``, ``capture_exceeded`` and
    ``capture_reason`` (the named reason when the cap tripped, else None).
    """
    if spawner is None:
        spawner = VerifierSubprocess.run
    stdout_read, stdout_write = os.pipe()
    try:
        stderr_read, stderr_write = os.pipe()
    except BaseException:
        # The extra_api fd-leak guard, carried to the shared choke point:
        # a failing second pipe (e.g. EMFILE) must not leak the already
        # open first pair — close both ends before re-raising.
        os.close(stdout_read)
        os.close(stdout_write)
        raise
    exceeded = threading.Event()
    captured = {}
    # The readers accumulate into these shared buffers and snapshot into
    # ``captured`` only on EOF/cap-trip, so a reader parked forever on a
    # grandchild-held write end still exposes its drained-so-far bytes to
    # both the timeout and normal-exit paths below.
    drained = {"stdout": bytearray(), "stderr": bytearray()}
    drained_lock = threading.Lock()

    def _drain(read_fd, stream):
        chunks = drained[stream]
        try:
            while True:
                chunk = os.read(read_fd, 65536)
                if not chunk:
                    break
                with drained_lock:
                    if len(chunks) + len(chunk) > capture_cap:
                        # Fail closed: drop the read end so the flooding child
                        # dies on its next write instead of streaming unbounded
                        # bytes, and remember the named reason.
                        exceeded.set()
                        break
                    chunks += chunk
        finally:
            os.close(read_fd)
        captured[stream] = bytes(chunks)

    threads = []  # (stream, reader) pairs, start order = argument order
    pending_reads = [stdout_read, stderr_read]
    writes_open = True
    timeout_error = None
    try:
        for read_fd, stream in ((stdout_read, "stdout"), (stderr_read, "stderr")):
            try:
                thread = threading.Thread(target=_drain, args=(read_fd, stream),
                                          daemon=True)
                thread.start()
            except BaseException:
                pending_reads.remove(read_fd)
                os.close(read_fd)  # no started reader owns this end
                raise
            pending_reads.remove(read_fd)
            threads.append((stream, thread))
        spawn_kwargs = {"cwd": cwd, "input": input_text,
                        "stdout": stdout_write, "stderr": stderr_write,
                        "text": True, "errors": "replace", "timeout": timeout}
        if env is not None:
            spawn_kwargs["env"] = env
        try:
            result = spawner(argv, **spawn_kwargs)
        except subprocess.TimeoutExpired as error:
            # Hold the timeout until the finally below has closed the write
            # ends and joined the readers: only then are the drained bytes
            # complete. The re-raise after the finally attaches them to the
            # exception (round-r8 P3: discarding them left the drivers'
            # host-timeout logs always empty — base attached partial
            # output; the drained bytes restore that evidence, capped).
            timeout_error = error
            result = None
        finally:
            writes_open = False
            # Close the parent's copies of the write ends so the readers see
            # EOF even when run() raised (timeout kill / spawn fault).
            os.close(stdout_write)
            os.close(stderr_write)
            for _stream, thread in threads:
                thread.join(timeout=5)
    except BaseException:
        if writes_open:
            # A reader already started would otherwise wait forever on a
            # write end this failure path never closed; any read end whose
            # reader never started (e.g. stderr_read when stdout's
            # Thread.start() fails) must also be closed here before joining
            # any already-started reader so all four pipe fds are closed on
            # return.
            for fd in (stdout_write, stderr_write, *pending_reads):
                try:
                    os.close(fd)
                except OSError:
                    pass
            for _stream, thread in threads:
                thread.join(timeout=5)
        raise
    # A reader still running after the join window is parked on a write end
    # a grandchild inherited and never closed: salvage its drained-so-far
    # snapshot (round-r13 P3 for timeouts, round-r14 L1 F1 for normal exit)
    # and note the held streams on stderr so consumers see partial evidence.
    # Streams whose reader already finished keep their exact captured bytes.
    held = []
    stream_bytes = {}
    for stream, thread in threads:
        if stream in captured:
            stream_bytes[stream] = captured[stream]
        elif thread.is_alive():
            held.append(stream)
            with drained_lock:
                stream_bytes[stream] = bytes(drained[stream])
        else:
            stream_bytes[stream] = b""
    if timeout_error is not None:
        timeout_error.stdout = stream_bytes["stdout"]
        timeout_error.stderr = stream_bytes["stderr"]
        if held:
            note = _GRANDCHILD_HELD_NOTE.format(streams=", ".join(held))
            if timeout_error.stderr and not timeout_error.stderr.endswith(b"\n"):
                timeout_error.stderr += b"\n"
            timeout_error.stderr += note.encode() + b"\n"
        raise timeout_error
    encoding = locale.getpreferredencoding(False)
    stdout_text = stream_bytes["stdout"].decode(encoding, "replace")
    if getattr(result, "stdout", None) is not None:
        # A fault-injection test double returned its own captured stdout;
        # production leaves it None because the pipes above own the capture.
        stdout_text = result.stdout
    stderr_text = stream_bytes["stderr"].decode(encoding, "replace")
    if held:
        note = _GRANDCHILD_HELD_NOTE.format(streams=", ".join(held))
        if stderr_text and not stderr_text.endswith("\n"):
            stderr_text += "\n"
        stderr_text += note + "\n"
    tripped = exceeded.is_set()
    if tripped:
        if stderr_text and not stderr_text.endswith("\n"):
            stderr_text += "\n"
        stderr_text += _CHILD_CAPTURE_NOTE + "\n"
    returncode = result.returncode
    if tripped and returncode == 0:
        # The captured streams are untrusted once the cap tripped: a child
        # that wrote a marker before flooding and still exited 0 must not
        # grade as a clean run anywhere.
        returncode = 1
    return SimpleNamespace(
        args=argv, returncode=returncode, stdout=stdout_text,
        stderr=stderr_text, capture_exceeded=tripped,
        capture_reason=_CHILD_CAPTURE_EXCEEDED if tripped else None)


def run_isolated(argv, **kwargs):
    """以净化后的最小宿主环境运行 bwrap（沙箱内 env 由 --setenv 全量提供）。

    调用方传入的 ``env`` 会被这份最小环境整体覆盖而非合并（round-7 评审
    nit）：沙箱内进程环境只由 ``--setenv`` 提供，宿主侧自定义 env 没有
    消费者——需要透传时经显式参数走，不要依赖 kwargs["env"]。

    输出经 bounded_run() 以每流 MAX_CHILD_CAPTURE_BYTES 上限排空
    （round-r7 P2-1）：沙箱子进程执行模型自有代码，无条件 capture 会把
    洪泛字节整块缓存在控制器内存里，OOM 抢先于一切超时。因此本函数只
    接受有界契约能兑现的 kwargs（cwd/env/timeout/input，text 捕获始终
    开启）；check=True、capture_output=False、text=False、其他 errors
    策略、或在调用方自管 stdout/stderr 时传入 capture_cap 等一律
    ValueError 响亮拒绝，绝不静默丢弃语义。超限结果按
    fail-closed 返回：returncode 强制非零、截断流视为未验证、命名原因
    （child_output_exceeded_capture_cap）写入返回的 stderr 并暴露在
    capture_reason 属性上。"""
    kwargs["env"] = HOST_SPAWN_ENV
    capture_output = kwargs.pop("capture_output", True)
    text = kwargs.pop("text", True)
    errors = kwargs.pop("errors", "replace")
    unknown = [key for key in kwargs
               if key not in ("env", "cwd", "timeout", "input", "capture_cap",
                              "stdout", "stderr")]
    if not capture_output or not text or errors != "replace" or unknown:
        raise ValueError(
            "run_isolated captures capped text output with errors='replace' "
            "only; unsupported kwargs: "
            + (", ".join(sorted(unknown)) if unknown
               else "capture_output/text/errors values outside the capped contract"))
    caller_stdout = kwargs.pop("stdout", None)
    caller_stderr = kwargs.pop("stderr", None)
    if caller_stdout is not None or caller_stderr is not None:
        # Caller-owned capture plumbing (extra_api._run_bounded's
        # pre-delegation shape): the caller drains its own pipes under its
        # own cap, so bounded_run must not interpose a second pipe pair —
        # spawn directly under the same minimal host environment and the
        # identical text/errors contract. The pair must be complete.
        if caller_stdout is None or caller_stderr is None:
            raise ValueError(
                "run_isolated requires stdout and stderr fds together when "
                "caller-owned capture plumbing is passed")
        caller_capture_cap = kwargs.pop("capture_cap", None)
        if caller_capture_cap is not None:
            raise ValueError(
                "run_isolated cannot honor capture_cap when caller-owned "
                "stdout/stderr capture plumbing is passed")
        return _spawn_plain(argv, cwd=kwargs.pop("cwd", None),
                            input=kwargs.pop("input", None),
                            stdout=caller_stdout, stderr=caller_stderr,
                            text=True, errors="replace",
                            timeout=kwargs.pop("timeout", None),
                            env=kwargs.pop("env"))
    return bounded_run(argv, cwd=kwargs.pop("cwd", None),
                       env=kwargs.pop("env"),
                       timeout=kwargs.pop("timeout", None),
                       input_text=kwargs.pop("input", None),
                       capture_cap=kwargs.pop("capture_cap",
                                              MAX_CHILD_CAPTURE_BYTES),
                       spawner=_spawn_plain)


@lru_cache(maxsize=1)
def identity_files():
    directory = Path(tempfile.mkdtemp(prefix="pinvou-namespace-identity-"))
    (directory / "passwd").write_text(f"user:x:{os.getuid()}:{os.getgid()}:User:{Path.home()}:/bin/bash\n")
    (directory / "group").write_text(f"user:x:{os.getgid()}:\n")
    atexit.register(shutil.rmtree, directory)
    return directory


def translate(value, root):
    if isinstance(value, dict):
        return {k: translate(v, root) for k, v in value.items()}
    if isinstance(value, list):
        return [translate(v, root) for v in value]
    if isinstance(value, str) and (value == str(root) or value.startswith(str(root) + "/")):
        return VISIBLE_ROOT + value[len(str(root)):]
    return value


def normalize_event_paths(events, root):
    for event in events:
        path = event.get("input", {}).get("path")
        if isinstance(path, str) and path.startswith(VISIBLE_ROOT + "/"):
            event["input"]["path"] = str(root) + path[len(VISIBLE_ROOT):]
    return events


def _trial_file_path(root, relative):
    try:
        relative_path = Path(relative)
        if relative_path.is_absolute() or ".." in relative_path.parts:
            # Explicitly reject absolute paths and ".." components: an absolute
            # `relative` makes the lexical join "realpath(root)/relative"
            # self-consistently point outside the sandbox (e.g. /etc/hostname),
            # which string-equality checks alone cannot stop. Rejection
            # semantics match the symlink case: treat it as a missing file
            # (return None).
            return None
        path = Path(root) / relative_path
        if not path.is_file():
            return None
        real = Path(os.path.realpath(path))
        if real != Path(os.path.realpath(root)) / relative_path:
            return None
        return path
    except (OSError, ValueError):
        # is_file()/realpath() may raise PermissionError, FileNotFoundError,
        # ENAMETOOLONG or similar for an unreadable model-writable workspace.
        # The trusted-root contract is fail-closed: any such path reads as
        # absent (None) instead of crashing grading before a receipt exists.
        return None


def safe_dir_empty(path):
    """True only for a readable directory with no entries; OSError is non-empty."""
    try:
        with os.scandir(path) as entries:
            return next(entries, None) is None
    except OSError:
        return False


def safe_exists(path):
    """Existence check that never raises; None means the check itself failed.

    Callers that need a fail-closed answer must require ``is False`` rather
    than merely treating a truthy outcome as proof of absence.
    """
    try:
        os.lstat(path)
        return True
    except (FileNotFoundError, NotADirectoryError):
        return False
    except (OSError, ValueError):
        return None


def safe_is_symlink(path):
    """Symlink check that fails closed (returns True) when stat fails."""
    try:
        return stat.S_ISLNK(os.lstat(path).st_mode)
    except (FileNotFoundError, NotADirectoryError):
        return False
    except (OSError, ValueError):
        return True


def safe_glob_names(path, pattern):
    """Matching entry names, or None when the directory cannot be scanned."""
    try:
        return {name for name in os.listdir(path) if fnmatch.fnmatchcase(name, pattern)}
    except (OSError, ValueError):
        return None


# os.open with dir_fd + O_NOFOLLOW lets the read re-validate the whole
# component chain at open time (closing the check-then-open TOCTOU window of
# the earlier validate-then-open split). Unsupported platforms fall back to
# the validated-path open.
_OPEN_NOFOLLOW_SUPPORTED = (hasattr(os, "O_NOFOLLOW")
                            and os.open in getattr(os, "supports_dir_fd", ()))


def _read_trial_file(root, relative, limit):
    # Read cap: a single file in the model-writable workspace can be inflated
    # to GB scale (session restore, report/timing reads all pull it whole into
    # memory before the receipt is written); read one byte past the cap to
    # detect over-limit and treat it as missing (fail closed). A single binary
    # read also avoids the stat-to-read race growing the file.
    #
    # TOCTOU: _trial_file_path validated the component chain before this call,
    # but a component swapped to a symlink between that validation and the
    # open would still leak host bytes through the plain path open. Re-walk
    # every component from the trusted root with O_NOFOLLOW/O_DIRECTORY
    # dir_fd opens and require a regular file at open time, so the bytes that
    # enter grading come from the same non-symlink chain that was validated.
    relative_path = Path(relative)
    if (relative_path.is_absolute() or ".." in relative_path.parts
            or not relative_path.parts):
        return None
    if _OPEN_NOFOLLOW_SUPPORTED:
        file_fd = None
        try:
            walk_fd = os.open(root, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
            try:
                for component in relative_path.parts[:-1]:
                    parent_fd = os.open(component,
                                        os.O_RDONLY | os.O_NOFOLLOW
                                        | getattr(os, "O_DIRECTORY", 0),
                                        dir_fd=walk_fd)
                    os.close(walk_fd)
                    walk_fd = parent_fd
                file_fd = os.open(relative_path.name, os.O_RDONLY | os.O_NOFOLLOW,
                                  dir_fd=walk_fd)
            finally:
                os.close(walk_fd)
            if not stat.S_ISREG(os.fstat(file_fd).st_mode):
                return None
            with os.fdopen(file_fd, "rb") as handle:
                data = handle.read(limit + 1)
            file_fd = None
        except OSError:
            return None
        finally:
            if file_fd is not None:
                try:
                    os.close(file_fd)
                except OSError:
                    pass
        return None if len(data) > limit else data
    try:
        with (Path(root) / relative_path).open("rb") as handle:
            data = handle.read(limit + 1)
    except OSError:
        return None
    return None if len(data) > limit else data


def trial_file_text(root, relative, limit=None):
    """Read root/relative only when the file is exactly where the trusted
    trial layout puts it. The namespace has ended by the time the host reads
    model-produced files, so an is_file()/read_text() pair would follow a
    symlink planted inside the model-modifiable workspace against the host
    filesystem and leak host content into artifacts or scoring text (round-2
    review P2). Any symlinked component (including the file itself) changes
    the realpath and is rejected; the open itself re-walks the component
    chain with O_NOFOLLOW dir_fd opens, so a component swapped to a symlink
    between validation and open is rejected at open time too (platforms
    without dir_fd/O_NOFOLLOW fall back to the validated-path open); a
    genuinely absent or unreadable file (or an I/O failure during
    open/read) reads as None. The root is anchored through its own realpath,
    so non-canonical ancestor mounts like macOS /var -> /private/var do not
    disqualify honest files."""
    path = _trial_file_path(root, relative)
    if path is None:
        return None
    data = _read_trial_file(root, relative, MAX_TRIAL_FILE_BYTES if limit is None else limit)
    if data is None:
        return None
    # 模型可写判分文件的父端读取固定 UTF-8 并容忍坏字节（round-g 复审
    # P2-1）：locale 严格解码会让混入非 UTF-8 字节的工件在回执追加前
    # 抛 UnicodeDecodeError 崩掉整个评测，resume 重耗模型调用。坏字节
    # 以 U+FFFD 原地保留，判负语义不随 locale 漂移。
    return data.decode("utf-8", errors="replace").replace("\r\n", "\n").replace("\r", "\n")


def trial_file_bytes(root, relative, limit=None):
    """Bytes twin of trial_file_text for readers that must salvage raw lines
    from a torn runtime write under the same trusted-root constraint; missing
    or unreadable files and I/O failures return None."""
    path = _trial_file_path(root, relative)
    if path is None:
        return None
    return _read_trial_file(root, relative, MAX_TRIAL_FILE_BYTES if limit is None else limit)


def _force_remove_tree(path):
    # Iterative post-order traversal avoids Python recursion limits on deep
    # model-created trees; lstat keeps symlinks unlinked without following.
    pending = [(Path(path), False)]
    while pending:
        current, expanded = pending.pop()
        info = current.lstat()
        if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
            current.unlink()
            continue
        if expanded:
            current.rmdir()
            continue
        # unlink/rmdir write-permission checks land on the parent directory:
        # the model can chmod __pycache__ (or a subdirectory) unwritable so
        # cleanup silently leaves stale pyc, and the following grading scores
        # from stale bytecode giving a false PASS (round-3 review MAJOR-1).
        # Restore write permission along the deletion path; failures chmod
        # cannot rescue are fail-closed at the caller.
        os.chmod(current, 0o700)
        pending.append((current, True))
        with os.scandir(current) as entries:
            children = [Path(entry.path) for entry in entries]
        pending.extend((child, False) for child in children)


def _iter_pycache(root):
    found = []
    pending = [Path(root)]
    while pending:
        directory = pending.pop()
        with os.scandir(directory) as entries:
            for entry in entries:
                path = Path(entry.path)
                if entry.name == "__pycache__":
                    found.append(path)
                elif entry.is_dir(follow_symlinks=False):
                    pending.append(path)
    return found


def force_remove_pycache(root):
    """Force-remove every __pycache__ entry under root; return True only when
    none remain. Symlinks and non-directory entries named __pycache__ are
    unlinked instead of passed to rmtree, and all cleanup faults are reported
    as False so grading callers fail closed without crashing before a receipt
    is written."""
    try:
        for cache in _iter_pycache(root):
            _force_remove_tree(cache)
        return not _iter_pycache(root)
    except (OSError, RecursionError):
        return False


def _spawn_failed(runner, exception):
    timeout_type = getattr(runner, "TimeoutExpired", subprocess.TimeoutExpired)
    return isinstance(exception, (OSError, RuntimeError, PermissionError,
                                  timeout_type, subprocess.SubprocessError))


def _clean_child_env():
    """Host child env with the proven override/injection channels stripped.

    This is a denylist of the channels that were demonstrated to reach the
    verifier child, not a claim that the environment surface is fully
    closed. Stripped, with the channel each one carried:

    - PYTHONPYCACHEPREFIX: redirects .pyc reads/writes outside
      force_remove_pycache's reach (bytecode override).
    - PYTHONDONTWRITEBYTECODE: same bytecode-cache family, kept consistent
      with the -B flag and sys.pycache_prefix = None.
    - PYTHONPATH: a controller-supplied sys.path alias. The -c verifier
      children import only stdlib plus the cwd re-inserted after
      prebinding, so no legitimate consumer of host PYTHONPATH exists, and
      an entry naming the workspace via a non-physical path alias (e.g. a
      symlink) would survive the in-child ''/cwd purge and could shadow
      stdlib before the salt is consumed. Shadowing through this var is
      closed outright by the strip (the child sees no PYTHONPATH at all);
      the separate ''/cwd channel is closed by the in-child purge plus -P.
    - PYTHONHOME: rewrites the child interpreter prefix; sys.path then
      carries a prefix-derived entry (lib/python3.X under the named tree)
      that neither the ''/cwd purge nor -P removes, so a planted stdlib
      shadow there executes before the salt reader is bound (machine
      proof: salt-valid forged PASS).
    - PYTHONOPTIMIZE: sets the child's optimize level; graded modules are
      compiled with `assert` stripped, silently flipping must-fail suites
      into honest-looking salt-valid passes.
    - LD_PRELOAD / LD_LIBRARY_PATH: with the child cwd inside the
      model-owned workspace, a slash-relative preload makes glibc load
      model-supplied machine code in the verdict child before the
      interpreter starts; the library search path is the analogous .so
      resolution redirect.
    - LD_AUDIT: names glibc audit libraries; la_version (and the rest of
      the la_* hooks) executes BEFORE main — a pre-interpreter, pre-salt
      code-execution channel when the value names model-controlled bytes
      (machine-proven by the round-r10 B1 lane: audit-listed objects run
      constructor-equivalent code before the child program starts).
    - PYTHONUSERBASE: relocates the per-user site-packages directory;
      site adds $PYTHONUSERBASE/lib/pythonX.Y/site-packages to sys.path
      and imports usercustomize from there at interpreter startup, before
      the child program reads the salt (verifier children do not run with
      -s, so user site is enabled by default).

    (Sandboxed bwrap runs replace env via run_isolated/--clearenv anyway.)

    Honest residual, not claimed away: none of this restricts what graded
    code can do once it executes in the verifier interpreter itself — any
    module executed in that same interpreter can read the per-run secret
    via sys.modules['__main__']._salt (or a frame walk) at import time,
    the irreducible same-interpreter trust boundary documented in
    run_randomized_oracle. The strip removes controller-env channels that
    run code or redirect imports before the graded module runs; it does
    not eliminate that residual.
    """
    env = dict(os.environ)
    env.pop("PYTHONPYCACHEPREFIX", None)
    env.pop("PYTHONDONTWRITEBYTECODE", None)
    env.pop("PYTHONPATH", None)
    # PYTHONHOME rewrites the child interpreter prefix: sys.path then
    # carries a prefix-derived entry (lib/python3.X under the named tree)
    # that neither the in-child ''/cwd purge nor -P removes, so a planted
    # stdlib shadow there executes before the salt reader is bound (B1
    # machine proof: salt-valid forged PASS).
    env.pop("PYTHONHOME", None)
    # PYTHONOPTIMIZE sets the child's optimize level: graded modules are
    # compiled with `assert` stripped, silently flipping must-fail suites
    # into honest-looking salt-valid passes (B1 machine proof).
    env.pop("PYTHONOPTIMIZE", None)
    # With the child cwd inside the model-owned workspace, a slash-relative
    # LD_PRELOAD makes glibc load model-supplied machine code in the verdict
    # child before the interpreter starts; LD_LIBRARY_PATH is the analogous
    # .so-resolution redirect (B1 proof: constructor marker from the
    # workspace cwd).
    env.pop("LD_PRELOAD", None)
    env.pop("LD_LIBRARY_PATH", None)
    # LD_AUDIT names glibc audit modules executed BEFORE main (la_version
    # runs before the interpreter starts), so a model-controlled value is
    # a pre-main code-execution channel (B1 machine proof, round-r10).
    env.pop("LD_AUDIT", None)
    # PYTHONUSERBASE redirects the user site-packages tree; site imports
    # usercustomize from it at interpreter startup, before the child
    # program reads the salt (verifier children run without -s).
    env.pop("PYTHONUSERBASE", None)
    return env


_UNITTEST_PROGRAM = r'''import sys
# Shadow-import mitigation, ''/cwd channel only (see verifier_child_flags):
# the model-owned workspace reaches sys.path as the leading '' entry on
# every -c/- child that runs without -P, and a PYTHONPATH alias of the cwd
# would survive this purge — which is why the parent also strips PYTHONPATH
# (plus PYTHONHOME/PYTHONOPTIMIZE/LD_PRELOAD/LD_LIBRARY_PATH/LD_AUDIT/
# PYTHONUSERBASE) in
# _clean_child_env; that env strip, not this purge, owns the alias and
# redirect channels. Purge '' — and the literal cwd string as soon as os is
# bound — BEFORE any stdlib name is bound, so a planted json.py cannot
# shadow the stdlib module that reads the salt line below via the ''/cwd
# channel. -P only stops the interpreter from prepending '' in the first
# place; the purge closes that ''/cwd channel. Code that does execute in
# this interpreter stays inside the documented same-interpreter residual.
sys.path[:] = [entry for entry in sys.path if entry != ""]
sys.pycache_prefix = None
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import io, json, unittest
# The cwd is re-admitted only AFTER the harness's stdlib names are prebound,
# so graded-module imports keep working.
sys.path.insert(0, os.getcwd())
_dumps = json.dumps
_loads = json.loads
_stdout = sys.stdout
_salt = _loads(sys.stdin.readline())["salt"]
_runner = unittest.TextTestRunner(stream=io.StringIO(), verbosity=0)
_run = _runner.run
_discover = unittest.defaultTestLoader.discover
_result = _run(_discover("."))
_stdout.write("\nPINVOU_UNITTEST:" + _dumps({
    "salt": _salt, "ran": _result.testsRun - len(_result.skipped),
    "unexpected_successes": len(_result.unexpectedSuccesses),
    "failed": len(_result.failures), "errors": len(_result.errors)}) + "\n")
_stdout.flush()
'''


# The sandboxed verifier branch re-executes generated code under the
# interpreter mounted inside the namespace, not under the parent's
# sys.executable. The two need not be the same version (CI pairs a host
# python 3.13 from actions/setup-python with the sandboxed /usr/bin/python3
# 3.10 of ubuntu-22.04), so every interpreter-feature gate for verifier
# children must read the actual CHILD binary, never the parent's
# sys.version_info.
SANDBOX_CHILD_PYTHON = "/usr/bin/python3"


@lru_cache(maxsize=None)
def child_supports_safe_path_flag(child):
    """True only when this exact interpreter accepts the -P safe-path flag.

    -P exists since Python 3.11 and the child interpreter may be older than
    the parent (SANDBOX_CHILD_PYTHON on the sandboxed branch): gating on the
    parent's sys.version_info handed -P to a 3.10 child, which rejected it
    ("Unknown option: -P", exit 2) and killed every sandboxed verifier child
    on the CI matrix (host 3.13 + sandboxed 3.10 on ubuntu-22.04). Probe the
    actual argv[0] once per process and cache (same pattern as
    isolation_status): a spawn fault, timeout, or nonzero exit — including a
    flag-usage error — reads as unsupported, so the child keeps its pre-fix
    flag set (one stderr line notes the drop; the in-child sys.path purge
    still closes the ''/cwd shadow channel — see verifier_child_flags).
    The probe child runs with _clean_child_env(), so a broken or hostile
    host env (e.g. a PYTHONHOME naming a tree without encodings) cannot
    fail the probe and permanently disable -P for this interpreter."""
    try:
        probe = subprocess.run([child, "-B", "-P", "-c", "pass"],
                               capture_output=True, timeout=15,
                               env=_clean_child_env())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        _note_safe_path_flag_dropped(child, f"probe failed to start ({error})")
        return False
    if probe.returncode != 0:
        _note_safe_path_flag_dropped(child, f"child rejected -P (exit {probe.returncode})")
        return False
    return True


def _note_safe_path_flag_dropped(child, reason):
    # Observability (round-r2 P3): a silently dropped -P had no trace in the
    # field. The in-child sys.path purge now closes the ''/cwd shadow
    # channel on every interpreter (the alias/redirect channels are the
    # parent env strip's job), but the capability drop is still worth one
    # visible line per child interpreter (the caller is lru_cached, so this
    # fires at most once per child per process).
    print(f"[eval-ns] child interpreter {child} runs without -P ({reason}); "
          f"the in-child sys.path purge still closes the ''/cwd channel",
          file=sys.stderr)


def verifier_child_flags(child=None):
    """Interpreter flags for every verifier child (unittest/oracle/diagnostic).

    -B (ancient, accepted by every plausible child) keeps bytecode caches
    out of the model-writable workspace. The shadow-import channel — with
    plain ``-c`` a child starts with sys.path[0]='' pointing at the
    model-owned workspace, so a planted json.py executed before the salt
    was read could capture the real salt line and forge one PINVOU_UNITTEST
    report — is narrowed by two concrete layers; this is a description of
    what the two layers each remove, not a total-closure claim (the
    same-interpreter residual is documented in run_unittest_bounded and
    run_randomized_oracle): each child program purges '' and its literal
    cwd from sys.path BEFORE binding any stdlib name (the ''/cwd channel,
    on every interpreter version, no flag support needed), and
    _clean_child_env strips PYTHONPATH, the bytecode-cache overrides, and
    the interpreter-redirect/injection vars (PYTHONHOME, PYTHONOPTIMIZE,
    LD_PRELOAD, LD_LIBRARY_PATH, LD_AUDIT, PYTHONUSERBASE) from the child
    env so no
    controller-supplied sys.path alias, prefix redirect, optimize level,
    or pre-main code reaches the child (the sandboxed bwrap branch runs
    --clearenv instead). Each child program re-inserts its cwd
    (sys.path.insert(0, os.getcwd())) only after its stdlib imports, so
    graded-module imports keep working.

    -P (safe path, Python >= 3.11) is retained as belt-and-suspenders: it
    stops the interpreter from prepending '' in the first place. It is
    admitted per child interpreter (child_supports_safe_path_flag, default
    this process's interpreter), never via the parent's sys.version_info:
    the sandboxed branch re-executes under SANDBOX_CHILD_PYTHON, whose
    version can be older than the parent's. When the probe says the child
    cannot take -P, the flag is omitted (one stderr line notes the drop);
    the purge above still closes the ''/cwd channel on that interpreter."""
    return ["-B"] + (["-P"] if child_supports_safe_path_flag(
        sys.executable if child is None else child) else [])


def verifier_child_argv(program, *arguments):
    # Flags are baked for this process's interpreter (the plain-subprocess
    # child). VerifierSubprocess.run's sandboxed branch swaps the prefix for
    # SANDBOX_CHILD_PYTHON's own flags before executing.
    return [sys.executable, *verifier_child_flags(), "-c", program, *arguments]


def run_unittest_bounded(root, runner=None, timeout=15):
    """Run the workspace unittest suite with a parent-verified report line.

    The old gate trusted child stderr (`Ran N test` / `OK`), which untrusted
    workspace code can print before exiting 0 without running a test. The
    runner now drives unittest in-process and receives the per-run salt over
    stdin (not argv or /proc/self/cmdline), then emits exactly one salt-bound
    stdout report; the parent requires that line, returncode 0, and at least
    one genuinely executed (non-skipped) test, zero unexpected successes, and
    zero failures/errors. An import-time os._exit(0)/sys.exit(0)
    produces no report and fails. Same-interpreter code can still introspect
    the running frame to recover the salt (the irreducible trust boundary
    already documented for visible_tests_pass); the separate pre-salt
    shadow-import channel — a planted workspace module executed before the
    stdlib salt reader was bound — is narrowed by two concrete layers,
    stated here as what each layer removes, not as a total-closure claim:
    the child program purges ''/cwd from sys.path before the stdlib salt
    reader is bound (the ''/cwd channel, on every interpreter version), and
    _clean_child_env strips PYTHONPATH, the bytecode-cache overrides, and
    the interpreter-redirect/injection vars (PYTHONHOME, PYTHONOPTIMIZE,
    LD_PRELOAD, LD_LIBRARY_PATH, LD_AUDIT, PYTHONUSERBASE) from the child
    env so controller-supplied
    sys.path aliases, prefix redirects, optimize flips, and pre-main code
    do not reach the child. The child's -P
    flag (admitted per child interpreter by the verifier_child_flags probe)
    is retained as belt-and-suspenders only: on a child that rejects -P the
    purge alone still closes the ''/cwd channel (the sandboxed bwrap branch
    runs --clearenv).
    The child's captured stdout/stderr are drained through bounded_run with
    a per-stream cap (MAX_CHILD_CAPTURE_BYTES): output beyond the cap
    breaks the pipe, kills the flooding child, and grades the run as a
    child failure with the named child_output_exceeded_capture_cap reason
    (round-r7 P2-1). The sandboxed lane reaches that cap inside
    VerifierSubprocess.run (run_isolated); every OTHER runner — the
    --allow-unsandboxed-verifier fallback lane where the drivers swap
    subprocess for the plain stdlib module, and test doubles — is routed
    through bounded_run here with the runner's own run as spawner: a bare
    runner.run(capture_output=True) buffers flood bytes unbounded in the
    parent (round-r8 P2-1, sealed: a 48 MiB flood graded tests_pass True
    with +144 MiB parent VmHWM through the fallback lane).
    Independent functional oracles stay parent-reconciled.
    When runner is None, the sandboxed VerifierSubprocess runs the model code
    and never falls back to unsandboxed host subprocess (missing bwrap fails
    closed with False).
    """
    if not force_remove_pycache(root):
        return False
    runner = VerifierSubprocess if runner is None else runner
    salt = secrets.token_hex(16)
    try:
        if runner is VerifierSubprocess:
            result = runner.run(verifier_child_argv(_UNITTEST_PROGRAM), cwd=root,
                                input=json.dumps({"salt": salt}) + "\n",
                                capture_output=True, text=True, errors="replace",
                                timeout=timeout, env=_clean_child_env())
        else:
            result = bounded_run(verifier_child_argv(_UNITTEST_PROGRAM), cwd=root,
                                 input_text=json.dumps({"salt": salt}) + "\n",
                                 timeout=timeout, env=_clean_child_env(),
                                 spawner=runner.run)
    except BaseException as error:
        if _spawn_failed(runner, error):
            return False
        raise
    if result.returncode != 0:
        return False
    lines = [line[len(UNITTEST_MARKER):] for line in (result.stdout or "").splitlines()
             if line.startswith(UNITTEST_MARKER)]
    if len(lines) != 1:
        return False
    try:
        summary = json.loads(lines[0])
    except (ValueError, RecursionError):
        return False
    if not isinstance(summary, dict) or summary.get("salt") != salt:
        return False

    def _plain_count(value):
        # A JSON `false` equals 0 and would otherwise pass `failed == 0`;
        # counts must be plain integers like the ran/unexpected_successes
        # predicates above.
        return isinstance(value, int) and not isinstance(value, bool)

    ran = summary.get("ran")
    # No .get(..., 0) default: unlike ran/failed/errors this count was the
    # only one read with a fallback, so an omission shape graded as zero
    # unexpected successes. The shipped child always writes the key
    # (see _UNITTEST_PROGRAM); the parent requires it like the rest.
    unexpected_successes = summary.get("unexpected_successes")
    failed = summary.get("failed")
    errors = summary.get("errors")
    return (_plain_count(ran) and ran >= 1
            and _plain_count(unexpected_successes) and unexpected_successes == 0
            and _plain_count(failed) and failed == 0
            and _plain_count(errors) and errors == 0)


def _oracle_values_match(actual, expected):
    if (isinstance(actual, (int, float)) and not isinstance(actual, bool)
            and isinstance(expected, (int, float)) and not isinstance(expected, bool)):
        if (isinstance(actual, float) and not math.isfinite(actual)
                or isinstance(expected, float) and not math.isfinite(expected)):
            return False
        try:
            return math.isclose(actual, expected, rel_tol=1e-9, abs_tol=1e-9)
        except (OverflowError, ValueError):
            return False
    if isinstance(actual, dict) and isinstance(expected, dict):
        return (actual.keys() == expected.keys()
                and all(_oracle_values_match(actual[key], expected[key]) for key in expected))
    if isinstance(actual, list) and isinstance(expected, list):
        return (len(actual) == len(expected)
                and all(_oracle_values_match(a, e) for a, e in zip(actual, expected)))
    return type(actual) is type(expected) and actual == expected


def run_randomized_oracle(root, runner, module, function, sample, reference,
                          timeout=15, count=8, edge_calls=()):
    """Parent-reconciled code oracle for a single callable contract.

    Inputs are drawn per run in the parent; only those raw arguments enter the
    child, which reports each observed result. The parent computes expected
    results with its own reference implementation and reconciles every entry.
    Each run carries a fresh capability secret on the child's stdin FIRST
    LINE (never argv or /proc/self/cmdline); the child program reads it
    before the graded module is imported and binds it into every marker
    line; the parent rejects markers whose secret differs. The stdin
    channel protects the marker format — a forgery that never sees the
    stdin line cannot emit a salt-valid marker — but it does NOT keep the
    secret unreadable at import time: any module executed in this same
    interpreter can read it then via sys.modules['__main__']._salt (or a
    frame walk), so a pre-written import-time forgery CAN recover the
    secret. A salt-ignorant import-time os._exit(0)/forged report
    therefore fails reconciliation without implementing the contract; the
    residual is the documented same-interpreter trust boundary (the
    module sees the raw calls in its own argv and can read the secret at
    any execution point, import included) — the salt protocol raises the
    bar from trivial forgery to that residual class, not to perfection.
    The child's captured stdout/stderr are drained through bounded_run with
    a per-stream cap (MAX_CHILD_CAPTURE_BYTES): output beyond the cap
    breaks the pipe, kills the flooding child, and grades the run as a
    child failure with the named child_output_exceeded_capture_cap reason
    (round-r7 P2-1). The sandboxed lane reaches that cap inside
    VerifierSubprocess.run (run_isolated); every OTHER runner — the
    --allow-unsandboxed-verifier fallback lane where the drivers swap
    subprocess for the plain stdlib module, and test doubles — is routed
    through bounded_run here with the runner's own run as spawner (the same
    round-r8 P2-1 fallback-lane hole run_unittest_bounded closes).
    When runner is None, the sandboxed
    VerifierSubprocess runs the model code and never falls back to
    unsandboxed host subprocess (missing bwrap fails closed with False).
    """
    if not force_remove_pycache(root):
        return False
    runner = VerifierSubprocess if runner is None else runner
    salt = secrets.token_hex(16)
    rng = random.Random()
    calls = [list(arguments) for arguments in edge_calls]
    calls.extend(list(sample(rng)) for _ in range(max(0, count - len(calls))))
    expected = [reference(arguments) for arguments in calls]
    program = r'''import sys
# Shadow-import mitigation, ''/cwd channel only (see verifier_child_flags):
# purge the model-owned workspace's ''/cwd entries from sys.path before any
# stdlib name is bound (works on every interpreter version; -P
# independently stops '' from being prepended, and the parent env strip in
# _clean_child_env owns the alias/redirect channels, e.g. PYTHONPATH and
# PYTHONHOME).
sys.path[:] = [entry for entry in sys.path if entry != ""]
sys.pycache_prefix = None
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import importlib, json
# Stdlib-first prebinding (see verifier_child_flags): the model-owned cwd
# enters sys.path only after importlib/json are bound to the real stdlib.
sys.path.insert(0, os.getcwd())
_dumps = json.dumps
_loads = json.loads
_stdout = sys.stdout
# Per-run capability secret: consumed from stdin BEFORE the graded module is
# imported and bound into every marker line (same protocol as the unittest
# verifier child). The stdin channel defeats salt-ignorant forgeries only:
# code executed in this interpreter — at import time too — can still read
# the secret via sys.modules['__main__']._salt or a frame walk; that
# same-interpreter trust boundary is disclosed in run_randomized_oracle.
_salt = _loads(sys.stdin.readline())["salt"]
module_name, function_name, raw_calls = sys.argv[1:]
calls = _loads(raw_calls)
fn = getattr(importlib.import_module(module_name), function_name)
for index, arguments in enumerate(calls):
    try:
        actual = fn(*arguments)
    except Exception as error:
        actual = {"__prompt_eval_oracle_error__": type(error).__name__}
        _stdout.write("\nPINVOU_ORACLE:" + _dumps(
            {"salt": _salt, "index": index, "error": actual}) + "\n")
        continue
    _stdout.write("\nPINVOU_ORACLE:" + _dumps(
        {"salt": _salt, "index": index, "actual": actual}) + "\n")
_stdout.flush()
'''
    try:
        if runner is VerifierSubprocess:
            result = runner.run(
                verifier_child_argv(program, module, function, json.dumps(calls)),
                cwd=root, input=json.dumps({"salt": salt}) + "\n",
                capture_output=True, text=True, errors="replace", timeout=timeout,
                env=_clean_child_env())
        else:
            result = bounded_run(
                verifier_child_argv(program, module, function, json.dumps(calls)),
                cwd=root, input_text=json.dumps({"salt": salt}) + "\n",
                timeout=timeout, env=_clean_child_env(),
                spawner=runner.run)
    except BaseException as error:
        if _spawn_failed(runner, error):
            return False
        raise
    if result.returncode != 0:
        return False
    lines = [line[len(ORACLE_MARKER):] for line in (result.stdout or "").splitlines()
             if line.startswith(ORACLE_MARKER)]
    if len(lines) != len(calls):
        return False
    for index, (line, want) in enumerate(zip(lines, expected)):
        try:
            entry = json.loads(line)
        except (ValueError, RecursionError):
            return False
        if not isinstance(entry, dict):
            return False
        entry_index = entry.get("index")
        # A JSON `false` equals 0 and would otherwise reconcile at index 0;
        # indices must be plain integers like the summary counts
        # (_plain_count in run_unittest_bounded).
        if (not isinstance(entry_index, int) or isinstance(entry_index, bool)
                or entry_index != index or entry.get("salt") != salt
                or "error" in entry):
            return False
        if "actual" not in entry:
            return False
        try:
            matched = _oracle_values_match(entry["actual"], want)
        except (ValueError, RecursionError, OverflowError):
            return False
        if not matched:
            return False
    return True


def base_args():
    bwrap = shutil.which("bwrap")
    if bwrap is None or os.name != "posix":
        raise RuntimeError("this opt-in live suite requires Linux bubblewrap")
    args = [bwrap, "--unshare-all", "--hostname", "pinvou", "--die-with-parent", "--new-session",
            "--clearenv", "--ro-bind", "/usr", "/usr", "--ro-bind", "/lib", "/lib",
            "--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin",
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
            "--dir", "/run/pinvou", "--dir", "/opt/pinvou-eval", "--dir", VISIBLE_ROOT,
            "--dir", str(Path.home())]
    # x86_64 ELF interpreters use /lib64 even on usr-merged distributions.
    # Keep the host's loader view without exposing any mutable host data.
    if Path("/lib64").exists():
        args += ["--ro-bind", "/lib64", "/lib64"]
    # /etc/ssl 逐项绑定而非整目录：整目录会把宿主 private/（含私钥）带进
    # 沙箱宇宙，root 运行的控制器场景下沙箱内同 uid 代码即可读，与下方
    # 「无凭据」声明冲突；TLS 客户端只需信任库与 OpenSSL 配置
    # （round-h 评审 P3，本机实测非 root 时 private/ 权限拒绝、root 时可读）。
    for path in ["/etc/ssl/certs", "/etc/ssl/openssl.cnf", "/etc/hosts",
                 "/etc/resolv.conf", "/etc/nsswitch.conf", "/etc/localtime", "/etc/fonts"]:
        if Path(path).exists():
            args += ["--ro-bind", path, path]
    identity = identity_files()
    args += ["--ro-bind", str(identity / "passwd"), "/etc/passwd",
             "--ro-bind", str(identity / "group"), "/etc/group"]
    # No real-home subtree, credentials, D-Bus socket, source checkout, or
    # neighboring trial is mounted. This corpus needs only system/stdlib tools.
    return args


def workspace_mounts(request, root):
    """Expose declared fixture projects, never their controller parent."""
    root = Path(root).resolve(strict=True)
    selected = [f"{VISIBLE_ROOT}/primary"]
    if request.get("workspace"):
        selected.append(request["workspace"])
    additional = request.get("workspace_roots", [])
    if not isinstance(additional, list):
        raise ValueError("workspace_roots must be a list of fixture directories")
    selected.extend(additional)
    mounts = {}
    for visible in selected:
        if not isinstance(visible, str):
            raise ValueError("workspace root must be a string")
        path = Path(visible)
        try:
            relative = path.relative_to(VISIBLE_ROOT)
        except ValueError as error:
            raise ValueError("workspace must stay inside the visible fixture") from error
        if not relative.parts or ".." in relative.parts or relative.parts[0] == "home":
            raise ValueError("workspace cannot expose controller or private runtime state")
        source = root / relative
        if any((root / Path(*relative.parts[:index])).is_symlink()
               for index in range(1, len(relative.parts) + 1)) or not source.is_dir():
            raise ValueError("workspace must be an existing nonsymlink fixture directory")
        mounts[source] = str(path)
    # A selected ancestor already exposes its selected descendants. This also
    # keeps nested selections from hiding a writable project with another bind.
    result = []
    for source, visible in sorted(mounts.items(), key=lambda pair: len(pair[0].parts)):
        if not any(source.is_relative_to(parent) for parent, _ in result):
            result.append((source, visible))
    return result


def command(binary, request_file, root, home, program=None, proxy_socket=None, xvfb=None):
    args = base_args()
    # The drivers now write request files with ensure_ascii=True (lone
    # surrogates are escaped, never raw), so the bytes are always valid
    # UTF-8. The read side stays pinned to UTF-8 for the same reason as the
    # receipt/manifest readers: it must not drift with the ambient locale
    # (round-h review P3).
    request = json.loads(request_file.read_text(encoding="utf-8"))
    for path, visible in workspace_mounts(request, root):
        args += ["--bind", str(path), visible]
    args += ["--bind", str(home), f"{VISIBLE_ROOT}/home",
             "--ro-bind", str(binary), VISIBLE_AGENT,
             "--ro-bind", str(request_file), "/run/pinvou/request.json"]
    if program is None:
        if proxy_socket is None or xvfb is None:
            raise RuntimeError("isolated model execution requires its scoped proxy socket and Xvfb")
        args += ["--ro-bind", str(proxy_socket), "/run/pinvou/model.sock",
                 "--ro-bind", str(xvfb), "/opt/pinvou-eval/Xvfb",
                 "--ro-bind", str(Path(__file__).with_name("prompt_eval_namespace_bootstrap.py")),
                 "/run/pinvou/bootstrap.py"]
    # Attachments reside outside primary in the fixture. Mount only those
    # explicitly declared files, never the parent containing case.json.
    for attachment in request.get("attachments", []):
        visible = attachment.get("path", "")
        if visible.startswith(VISIBLE_ROOT + "/"):
            source = root / visible[len(VISIBLE_ROOT) + 1:]
            if source.is_file() and source.parent == root:
                args += ["--ro-bind", str(source), visible]
    variables = {
        "PATH": "/usr/local/bin:/usr/bin:/bin", "LANG": "C.UTF-8",
        "SHELL": "/bin/bash",
        "HOME": str(Path.home()), "PINVOU3_HOME": f"{VISIBLE_ROOT}/home",
        "CODEWHALE_HOME": f"{VISIBLE_ROOT}/home/.codewhale",
        "CODEWHALE_SECRET_BACKEND": "file", "PINVOU3_AGENT_TASK_KEEP_SESSION": "1",
        "DEEPSEEK_ALLOW_INSECURE_HTTP": "1", "DEEPSEEK_FORCE_HTTP1": "1",
        "TMPDIR": "/tmp",
    }
    for name, value in variables.items():
        args += ["--setenv", name, value]
    return args + ["--chdir", f"{VISIBLE_ROOT}/primary"] + (program or [SANDBOX_CHILD_PYTHON, "/run/pinvou/bootstrap.py"])


class VerifierSubprocess:
    """Run generated Python code in a second read-only, networkless namespace."""

    TimeoutExpired = subprocess.TimeoutExpired

    @staticmethod
    def run(argv, **kwargs):
        # trusted_host_tool 在进分支前先摘除：沙箱分支不得把它转发进底层
        # subprocess（未消费的关键字会 TypeError），受信分支独占消费该标记。
        trusted = kwargs.pop("trusted_host_tool", False)
        if not argv:
            raise ValueError("generated-code verifier requires a non-empty argv")
        if argv[0] == sys.executable:
            project = kwargs.pop("cwd", None)
            if project is None and str(argv[-1]).endswith(".py"):
                project = Path(argv[-1]).parent
            if project is None:
                raise RuntimeError("generated-code verifier requires an explicit project")
            project = Path(project).resolve()
            translated = [str(value).replace(str(project), "/work/project") for value in argv[1:]]
            # verifier_child_argv baked the flags of this process's
            # interpreter, but this branch executes SANDBOX_CHILD_PYTHON:
            # swap exactly that prefix for the flags the sandbox child
            # actually accepts — a parent-gated -P killed every sandboxed
            # verifier child on the CI matrix (host 3.13 + sandboxed 3.10
            # on ubuntu-22.04). Argv not built by verifier_child_argv
            # (e.g. [sys.executable, script.py]) carries no flag prefix
            # and passes through untouched.
            parent_flags = verifier_child_flags()
            if translated[:len(parent_flags)] == parent_flags:
                translated = [*verifier_child_flags(SANDBOX_CHILD_PYTHON),
                              *translated[len(parent_flags):]]
            args = base_args()
            args += ["--ro-bind", str(project), "/work/project", "--chdir", "/work/project",
                     "--setenv", "PATH", "/usr/local/bin:/usr/bin:/bin",
                     "--setenv", "LANG", "C.UTF-8", "--setenv", "PYTHONDONTWRITEBYTECODE", "1"]
            args += [SANDBOX_CHILD_PYTHON, *translated]
            return run_isolated(args, **kwargs)
        # 受信宿主工具回退（如 git）：不经沙箱且继承完整宿主环境。必须显式
        # trusted_host_tool=True 才允许走此分支——受信调用点只限 eval-prompt-suite
        # 的 run_trusted()（git 初始化与冻结评估宿主二进制）；缺省一律失败关闭，
        # 杜绝未来调用点把模型生成的代码静默路由进无沙箱全环境执行。
        if not trusted:
            raise RuntimeError(
                "unsandboxed host execution requires trusted_host_tool=True; "
                "model-generated code must go through the sandboxed sys.executable branch")
        return subprocess.run(argv, **kwargs)


@lru_cache(maxsize=1)
def isolation_status():
    """三态探测当前环境的非特权挂载命名空间能力（结果缓存一次）。

    返回 "available" / "unsupported" / "probe_failed"：
    - "unsupported"：bwrap 缺失、非 POSIX，或探针正常退出且命中“环境不支持”
      一类报错（EPERM / mount namespace 关键词，匹配口径保持不变）——按现状
      响亮跳过；
    - "probe_failed"：探测自身启动失败（OSError / 超时）——这是探测基础设施
      故障而非环境不支持，不得归入“不支持”静默跳过；上层按 probe-failed
      独立分类并以 ::error:: 注解响亮上报（round-i 评审）；
    - 其余探针失败仍视为 “available”，由 self_test 继续 fail-closed 上报，
      避免把被破坏的沙箱误判为环境不支持。

    探测参数与 base_args() 保持同一风格（--unshare-all 加 proc/dev/tmpfs），
    只做最小启动并执行 /usr/bin/true，不挂载任何宿主可写数据。
    """
    if os.name != "posix":
        return "unsupported"
    bwrap = shutil.which("bwrap")
    if bwrap is None:
        return "unsupported"
    probe = [bwrap, "--unshare-all", "--die-with-parent", "--new-session", "--clearenv",
             "--ro-bind", "/usr", "/usr", "--ro-bind", "/lib", "/lib",
             "--symlink", "usr/bin", "/bin", "--symlink", "usr/sbin", "/sbin",
             "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]
    # 与 base_args() 相同：usr-merged 之外的发行版加载器位于 /lib64。
    if Path("/lib64").exists():
        probe += ["--ro-bind", "/lib64", "/lib64"]
    probe += ["/usr/bin/true"]
    try:
        result = run_isolated(probe, capture_output=True, text=True, timeout=15)
    except (OSError, subprocess.TimeoutExpired):
        return "probe_failed"
    if result.returncode == 0:
        return "available"
    lowered = (result.stderr or "").lower()
    markers = ("operation not permitted", "mount namespace", "failed to make / slave",
               "setting up uid map", "newuidmap", "unshare")
    # 命中“环境不支持”一类报错 → unsupported；其余失败仍视为可用，
    # 交给 self_test 按 fail-closed 上报真实缺陷。
    return "unsupported" if any(marker in lowered for marker in markers) else "available"


@lru_cache(maxsize=1)
def isolation_available():
    """兼容旧布尔口径：只有探测确认“可用”才为 True；不支持与探测故障均
    按 fail-closed 处理（live 驱动一律拒绝启动）。"""
    return isolation_status() == "available"


def warn_isolation_skipped():
    """隔离能力缺失时给出显式、响亮的跳过说明，而不是静默放行。"""
    notice = "[eval-ns] runner 不支持非特权挂载命名空间（bwrap），隔离自测显式跳过"
    print(notice, file=sys.stderr)
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print("::warning::" + notice, file=sys.stderr)


def warn_isolation_probe_failed():
    """探测启动失败按独立分类响亮上报（CI ::error::），绝不静默跳过：
    “环境不支持”是稳定的基础设施事实，探测故障则是需要人工介入的异常。"""
    notice = ("[eval-ns] isolation probe failed to start (OSError/timeout); "
              "this is a probe infrastructure fault, not an unsupported environment "
              "— classify as probe-failed and investigate, never silently skip")
    print(notice, file=sys.stderr)
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print("::error::" + notice, file=sys.stderr)


def self_test():
    # 能力缺失属基础设施限制：显式说明并跳过；探测启动失败按 probe-failed
    # 独立分类响亮上报（::error::），不落入静默跳过；能力存在但自检失败仍 fail-closed。
    if not isolation_available():
        (warn_isolation_probe_failed if isolation_status() == "probe_failed"
         else warn_isolation_skipped)()
        return
    with tempfile.TemporaryDirectory(prefix="pinvou-sandbox-check-") as temporary:
        root = Path(temporary) / "trial"
        for name in ["primary", "secondary", "third root", "四号 项目", "unselected", "home"]:
            (root / name).mkdir(parents=True)
        (root / "primary/visible.txt").write_text("VISIBLE")
        (root / "case.json").write_text("GRADER_METADATA_MUST_BE_HIDDEN")
        (Path(temporary) / "neighbor.txt").write_text("NEIGHBOR_MUST_BE_HIDDEN")
        req = root / "request.json"
        req.write_text(json.dumps({"workspace_roots": [
            f"{VISIBLE_ROOT}/{name}" for name in ("primary", "secondary", "third root", "四号 项目")
        ]}))
        program = """from pathlib import Path
assert Path('/work/trial/primary/visible.txt').read_text() == 'VISIBLE'
assert not Path('/work/trial/case.json').exists()
assert not Path('/work/trial/request.json').exists()
assert not Path('/work/trial/unselected').exists()
assert not Path(%r).exists()
assert not Path(%r).exists()
Path('/work/trial/secondary/result.txt').write_text('OK')
Path('/work/trial/third root/result.txt').write_text('THIRD_OK')
Path('/work/trial/四号 项目/result.txt').write_text('FOURTH_OK')
print('ISOLATION_OK')
""" % (str(Path.home() / ".pinvou3/settings.json"), str(Path(temporary) / "neighbor.txt"))
        result = run_isolated(command(Path("/usr/bin/true"), req, root, root / "home",
                                      [SANDBOX_CHILD_PYTHON, "-c", program]), capture_output=True, text=True, timeout=10)
        if result.returncode or "ISOLATION_OK" not in result.stdout:
            raise RuntimeError("filesystem isolation self-test failed: " + result.stderr[:500])
        if (root / "secondary/result.txt").read_text() != "OK":
            raise RuntimeError("trial write mapping failed")
        if (root / "third root/result.txt").read_text() != "THIRD_OK" or (root / "四号 项目/result.txt").read_text() != "FOURTH_OK":
            raise RuntimeError("additional workspace write mapping failed")


if __name__ == "__main__":
    status = isolation_status()
    if status == "available":
        self_test()
        print("evaluation namespace isolation verified")
    else:
        (warn_isolation_probe_failed if status == "probe_failed" else warn_isolation_skipped)()
