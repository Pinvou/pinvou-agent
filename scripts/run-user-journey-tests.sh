#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PYTHONIOENCODING="${PYTHONIOENCODING:-utf-8}"
export PYTHONUTF8="${PYTHONUTF8:-1}"
if [ -z "${CHROME:-}" ]; then
  CHROME="$(node -e "const fs=require('fs');const p=['C:\\\\Program Files\\\\Google\\\\Chrome\\\\Application\\\\chrome.exe','C:\\\\Program Files (x86)\\\\Google\\\\Chrome\\\\Application\\\\chrome.exe','C:\\\\Program Files\\\\Microsoft\\\\Edge\\\\Application\\\\msedge.exe','C:\\\\Program Files (x86)\\\\Microsoft\\\\Edge\\\\Application\\\\msedge.exe','/snap/bin/chromium','/usr/bin/chromium','/usr/bin/chromium-browser','/usr/bin/google-chrome','/usr/bin/google-chrome-stable'].find(x=>fs.existsSync(x));if(p)process.stdout.write(p);" 2>/dev/null || true)"
  if [ -n "$CHROME" ]; then export CHROME; fi
fi

run_required() {
  echo "== $* =="
  (cd "$ROOT" && "$@")
}

# Per-leg install bound for the lanes below. The probe tests GNU-ness, not
# mere existence (the npm-ci-bounded.sh discipline): on Windows hosts
# System32's unrelated `timeout.exe` sits on PATH ahead of Git's coreutils and
# rejects the GNU flags with "Invalid syntax", failing the lane — and, under
# `set -euo pipefail`, aborting the whole script — before the command starts;
# stock macOS ships no coreutils `timeout` at all, where a bare `timeout`
# would exit 127 for the same effect. Hosts with perl keep their budget
# through the polling-deadline branch below; only hosts missing both run
# unbounded, with a loud warning. --kill-after escalates to SIGKILL for
# children that ignore SIGTERM (the repo-wide timeout convention).
run_with_timeout() {
  local secs="$1"; shift
  if timeout --version >/dev/null 2>&1; then
    timeout --kill-after=15 "$secs" "$@"
  elif command -v perl >/dev/null 2>&1; then
    # No GNU timeout (macOS images): keep the requested budget with a perl
    # deadline covering the whole process lifetime including connection
    # setup — the pinned npm's fetch-timeout is a socket-IDLE bound that the
    # agent installs only after connect, so a registry stall during
    # connection setup had no deadline and the package's test:user-journey
    # entry (no outer CI job cap on local runs) burned its window (review P2
    # @a6d2a789a). The deadline is enforced by waitpid polling + SIGKILL,
    # NOT by alarm: perlport marks alarm across exec unreliable on native
    # Win32 perl builds, measurable on the supported Windows Git Bash lane
    # (review P2 @1b2e4ce53: a 1s budget returned success after ~3s under
    # the previous alarm one-liner there). The spawn side is port-branchd
    # ($^O): on native Win32 perl ($^O "MSWin32") fork returns a
    # pseudo-process whose ID is NOT the real exec'd command (perlfork#exec;
    # killing it hits the waiting pseudo-process — review P2 @28b3a416c), so
    # that port uses the documented system(1, LIST) background-spawn
    # contract whose returned pid IS the real process and accepts
    # kill/waitpid; POSIX, MSYS and Cygwin perls have real fork and take the
    # fork/exec arm. The expiry kill is TREE-wide (review P2 @61f8bdd80):
    # a direct-child-only SIGKILL orphans npm's own install children, which
    # would keep working after the caller already reported the deadline
    # failure. On the fork arm the child becomes its own process-group
    # leader (setpgrp(0,0)) and expiry kills the whole group (-pid, direct
    # pid as the setpgrp-failure fallback); on the native arm taskkill /T
    # /F terminates the documented process tree. Command-neutral: the pip
    # lane gets the same protection.
    echo "warning: GNU timeout not found; running under a perl polling deadline (${secs}s): $*" >&2
    perl -e '
use POSIX qw(WNOHANG);
my $secs = shift;
my $win = ($^O eq "MSWin32");
my $pid;
if ($win) {
  $pid = system 1, @ARGV;
  if (!$pid) { print STDERR "spawn failed: $!\n"; exit 127 }
} else {
  $pid = fork();
  if (!defined $pid) { print STDERR "fork failed: $!\n"; exit 127 }
  if ($pid == 0) { setpgrp(0, 0); exec(@ARGV) or exit 127 }
}
my $deadline = time() + $secs;
for (;;) {
  my $done = waitpid($pid, WNOHANG);
  if ($done == $pid) { my $rc = $?; exit(($rc & 127) ? 128 + ($rc & 127) : $rc >> 8) }
  if ($done < 0) { exit 127 }
  if (time() >= $deadline) {
    if ($win) { system("taskkill", "/T", "/F", "/PID", $pid) } else { kill 9, -$pid }
    kill 9, $pid;
    waitpid($pid, 0);
    exit 124;
  }
  select undef, undef, undef, 0.05;
}
' "$secs" "$@"
  else
    # Command-neutral on purpose (review P3): this wrapper also bounds the
    # pip lane, so the degraded warning must not promise npm-specific fetch
    # bounds it does not apply.
    echo "warning: GNU timeout and perl unavailable; running without a total per-leg bound: $*" >&2
    "$@"
  fi
}

# The optional runners are multi-minute browser suites, so their output stays on
# the terminal and is tee'd to a scratch file for the marker check below, rather
# than captured into a variable that would show nothing until the runner exits.
# Cleanup runs from a trap because an interrupted suite is both the case this
# helper exists for and the one path that never reaches the end of the function.
journey_log=""
cleanup_journey_log() {
  if [ -n "$journey_log" ]; then
    rm -f -- "$journey_log"
    journey_log=""
  fi
}
trap cleanup_journey_log EXIT
trap 'cleanup_journey_log; trap - INT; kill -INT $$' INT
trap 'cleanup_journey_log; exit 143' TERM

# Exit code 2 counts as "skipped" only when the runner also printed its explicit
# SKIP: marker, so a real exit-2 failure is no longer swallowed. Both PIPESTATUS
# entries are needed, which forces a single-assignment snapshot: any simple
# command in between, an assignment included, already replaces the array.
run_optional_skip2() {
  echo "== $* =="
  local status=(0 0) rc tee_rc
  journey_log="$(mktemp)"
  (cd "$ROOT" && "$@" 2>&1) | tee "$journey_log" || status=("${PIPESTATUS[@]}")
  rc=${status[0]}
  tee_rc=${status[1]}
  if [ "$tee_rc" -ne 0 ]; then
    echo "warning: output capture failed, cannot honour a SKIP: marker for: $*" >&2
  elif [ "$rc" -eq 2 ] && grep -q '^SKIP:' "$journey_log"; then
    cleanup_journey_log
    echo "SKIP: optional dependency missing for: $*"
    return 0
  fi
  cleanup_journey_log
  return "$rc"
}

# Sourcing this file yields the helpers above without running the suite, so the
# marker-gated skip contract can be exercised directly by scripts/tests.
if [ "${BASH_SOURCE[0]}" != "$0" ]; then
  return 0
fi

# Portable fetch bound for the npm ci lanes below (the npm-ci-bounded.sh
# rationale): on hosts without GNU timeout the perl polling-deadline branch
# bounds the whole leg, but its SIGKILL leaves npm's own fetch bookkeeping no
# cleaner than any kill, and on hosts missing both timeout and perl the leg
# runs unbounded — either way npm's own --fetch-timeout/--fetch-retries must
# ride every lane as the inner bound. A 0-valued NPM_FETCH_TIMEOUT_MS reaches npm verbatim and
# npm-registry-fetch coerces it (`timeout: opts.timeout || 30 * 1000`) to a
# 30s idle bound — silently replacing the intended bound with an arbitrary
# tighter one; leading zero forms (00, 000) are numeric-cased by npm to the
# same 0, so they are refused too (NPM_FETCH_RETRIES=0 is a legitimate "no
# retries, one bounded attempt" and stays allowed). The block sits below the
# source guard so sourcing this file for the helper contract neither runs it
# nor leaks the variables into the sourcing shell.
NPM_FETCH_TIMEOUT_MS="${NPM_FETCH_TIMEOUT_MS:-120000}"
NPM_FETCH_RETRIES="${NPM_FETCH_RETRIES:-2}"
case "$NPM_FETCH_TIMEOUT_MS" in *[!0-9]*|0*)
  echo "error: NPM_FETCH_TIMEOUT_MS must be a positive integer (ms) without leading zeros; got: ${NPM_FETCH_TIMEOUT_MS%%$'\n'*}" >&2
  exit 2 ;;
esac
case "$NPM_FETCH_RETRIES" in *[!0-9]*)
  echo "error: NPM_FETCH_RETRIES must be a non-negative integer; got: ${NPM_FETCH_RETRIES%%$'\n'*}" >&2
  exit 2 ;;
esac

run_required node pinvou3-app/tests/markdown_syntax_highlight.test.mjs
run_required node pinvou3-app/tests/windows_runtime_packaging_contract.test.js
run_required python3 -m unittest discover -s scripts/tests -p 'test_*.py'
if ! python3 -c 'import pptx, docx' >/dev/null 2>&1; then
  run_required run_with_timeout 1800 python3 -m pip install --quiet python-pptx python-docx
fi
run_required python3 scripts/mcp-server-contract-smoke.py
if [ ! -x "$ROOT/pinvou3-app/node_modules/.bin/vite" ]; then
  # Bounded like the pip lane above (r4 review): a wedged npm registry must
  # fail the leg, not eat the session.
  run_required run_with_timeout 1800 npm --prefix pinvou3-app ci --prefer-offline --no-audit --fetch-timeout="$NPM_FETCH_TIMEOUT_MS" --fetch-retries="$NPM_FETCH_RETRIES"
fi
if [ ! -d "$ROOT/remote-control-relay/node_modules/ws" ]; then
  run_required run_with_timeout 1800 npm --prefix remote-control-relay ci --prefer-offline --no-audit --fetch-timeout="$NPM_FETCH_TIMEOUT_MS" --fetch-retries="$NPM_FETCH_RETRIES"
fi
run_required npm --prefix pinvou3-app run build:ui
run_required npm --prefix remote-control-relay test
run_optional_skip2 node pinvou3-app/tests/ui_smoke.js
run_optional_skip2 node pinvou3-app/tests/settings_ui_smoke.js
run_optional_skip2 node pinvou3-app/tests/kb_smoke.js
run_optional_skip2 node pinvou3-app/tests/tool_store_smoke.js
run_optional_skip2 npm --prefix pinvou3-app run test:webui

if [ "${PINVOU3_AUDIT_LATEST_SESSIONS:-0}" != "0" ]; then
  run_required python3 scripts/session-replay-audit.py --latest "$PINVOU3_AUDIT_LATEST_SESSIONS"
fi

if [ -n "${PINVOU3_AUDIT_SESSION:-}" ]; then
  run_required python3 scripts/session-replay-audit.py "$PINVOU3_AUDIT_SESSION"
fi

if [ "${PINVOU3_RUN_L1:-0}" = "1" ]; then
  run_required env PINVOU3_L1_REQUIRE_VLLM=1 \
    cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml \
    --test l1_dialog_harness -- --ignored --test-threads=1
fi

# memory_e2e(集成测试文件,默认 #[ignore]):env 隔离域测试全量 + 真机 vLLM 记忆
# 行为,与 L1 同为手动验收路径;此前无任何 runner 入口(审计孤儿),在此接线。
if [ "${PINVOU3_RUN_MEMORY_E2E:-0}" = "1" ]; then
  run_required cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml \
    --test memory_e2e -- --ignored --test-threads=1
fi

echo "ALL USER JOURNEY SMOKES PASSED"
