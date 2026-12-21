#!/usr/bin/env bash
# Bounded `npm ci` for runners where GNU coreutils `timeout` is not on PATH.
#
# The Ubuntu lanes keep the plain `timeout --kill-after=15 <secs> npm ci`
# prefix. macOS runner images ship no coreutils `timeout` (Homebrew exposes
# only `gtimeout`), and on the Windows PowerShell lanes `timeout` resolves to
# System32's unrelated sleep utility, which rejects the GNU flags with
# "Invalid syntax" and fails the leg before npm even starts. Both host classes
# call this helper under `bash` instead: where `timeout` exists it is used with
# the same --kill-after discipline as the Ubuntu lanes; where it does not, the
# step degrades to a loud annotation rather than dying with exit 127 (or 1) at
# the first build step. The degrade loses the TOTAL per-leg bound, so npm's own
# --fetch-timeout/--fetch-retries are applied on both branches: a wedged
# registry connection or metadata request then still fails the leg instead of
# burning the job window (fetch-timeout is an IDLE bound: it fires on a
# wedged connection, a stalled metadata response, or a no-data stall
# mid-tarball; only a slow-but-progressing transfer escapes to the job cap).
#
# One bound per invocation line, mirroring the NpmCiBoundsPolicyTests contract:
# every npm ci lane in CI carries a per-leg bound so a wedged registry fails
# the leg, not the job window — including the bridge-prep lanes inside
# prepare-codex-bridge-runtime.sh (bash) and codex-bridge.js (spawnSync
# timeout), which the workflow-level pins cannot see (r12 review).
set -euo pipefail
secs="${1:?usage: npm-ci-bounded.sh <seconds> [extra npm ci args...]}"
shift
# Portable hang bound. The `timeout` prefix below only exists where GNU
# coreutils is on PATH; on the macOS images and the Windows lanes this helper
# degrades to a bare `npm ci`, and a wedged registry then burns the whole
# job window instead of failing the leg. npm's own fetch bounds close that
# hang class on every host, so they are applied on BOTH branches.
NPM_FETCH_TIMEOUT_MS="${NPM_FETCH_TIMEOUT_MS:-120000}"
NPM_FETCH_RETRIES="${NPM_FETCH_RETRIES:-2}"
# A 0-valued NPM_FETCH_TIMEOUT_MS reaches npm verbatim, and npm-registry-fetch
# coerces it (`timeout: opts.timeout || 30 * 1000`) to a 30s idle bound —
# silently replacing the intended bound with a tighter, arbitrary one. Leading
# zero forms (00, 000) are numeric-cased by npm to the same 0, so they are
# refused too (NPM_FETCH_RETRIES=0 is a legitimate "no retries, one bounded
# attempt" and stays allowed).
case "$NPM_FETCH_TIMEOUT_MS" in *[!0-9]*|0*)
  echo "::error::NPM_FETCH_TIMEOUT_MS must be a positive integer (ms) without leading zeros; got: ${NPM_FETCH_TIMEOUT_MS%%$'\n'*}" >&2
  exit 2 ;;
esac
case "$NPM_FETCH_RETRIES" in *[!0-9]*)
  echo "::error::NPM_FETCH_RETRIES must be a non-negative integer; got: ${NPM_FETCH_RETRIES%%$'\n'*}" >&2
  exit 2 ;;
esac
# Probe GNU-ness, not mere existence (r12 review): Windows images put
# System32's `timeout.exe` on PATH ahead of Git's coreutils, and it rejects
# `--version` — so an existence-only `command -v` probe could silently select
# the exact "Invalid syntax" failure this helper exists to prevent if the
# image PATH order changes. GNU timeout answers `--version`; System32's
# errors, sending us to the degrade branch.
if timeout --version >/dev/null 2>&1; then
  exec timeout --kill-after=15 "$secs" npm ci --prefer-offline --no-audit \
    --fetch-timeout="$NPM_FETCH_TIMEOUT_MS" --fetch-retries="$NPM_FETCH_RETRIES" "$@"
fi
# The degrade branch must still honor the invocation's own budget (review P2
# @7eaa9415a): the fetch-timeout flags below are socket-IDLE bounds in the
# pinned npm (11.21.3) — the agent installs the timer only after the
# connection and TLS handshake, so a registry stall during connection setup
# has no deadline and the macOS smoke/release jobs that pass 600s/900s here
# would burn the job window. Wrap npm in a perl deadline covering the whole
# process lifetime including connection setup. The deadline is enforced by
# waitpid polling + SIGKILL, NOT by alarm: perlport marks alarm across exec
# unreliable on native Win32 perl builds, and that is measurable on the
# supported Windows Git Bash lane (review P2 @1b2e4ce53: a 1s budget returned
# success after ~3s under the previous alarm one-liner there). The spawn side
# is port-branchd ($^O): on native Win32 perl ($^O "MSWin32") fork returns a
# pseudo-process whose ID is NOT the real exec'd command (perlfork#exec;
# killing it hits the waiting pseudo-process — review P2 @28b3a416c), so that
# port uses the documented system(1, LIST) background-spawn contract whose
# returned pid IS the real process and accepts kill/waitpid; POSIX, MSYS and
# Cygwin perls have real fork and take the fork/exec arm; degrade loudly only
# if perl itself is missing. A failed exec/spawn must not read as success
# (review P3): both arms answer 127 and the polling parent propagates it.
if command -v perl >/dev/null 2>&1; then
  echo "::warning::GNU timeout unavailable on $(uname -s); npm ci runs under a perl polling deadline (${secs}s, covering connection setup; fetch-timeout stays an idle bound for stalls after connect)"
  exec perl -e 'use POSIX qw(WNOHANG); my $secs = shift; my $win = ($^O eq "MSWin32"); my $pid;' \
    -e 'if ($win) { $pid = system 1, @ARGV; if (!$pid) { print STDERR "spawn failed: $!\n"; exit 127 } }' \
    -e 'else { $pid = fork(); if (!defined $pid) { print STDERR "fork failed: $!\n"; exit 127 } if ($pid == 0) { setpgrp(0, 0); exec(@ARGV) or exit 127 } }' \
    -e 'my $deadline = time() + $secs;' \
    -e 'while (1) { my $done = waitpid($pid, WNOHANG);' \
    -e 'if ($done == $pid) { my $rc = $?; exit(($rc & 127) ? 128 + ($rc & 127) : $rc >> 8) }' \
    -e 'if ($done < 0) { exit 127 }' \
    -e 'if (time() >= $deadline) { if ($win) { system("taskkill", "/T", "/F", "/PID", $pid) } else { kill 9, -$pid } kill 9, $pid; waitpid($pid, 0); exit 124 }' \
    -e 'select undef, undef, undef, 0.05 }' \
    "$secs" \
    npm ci --prefer-offline --no-audit \
    --fetch-timeout="$NPM_FETCH_TIMEOUT_MS" --fetch-retries="$NPM_FETCH_RETRIES" "$@"
fi
echo "::warning::GNU timeout and perl unavailable on $(uname -s); npm ci runs without a total per-leg bound and fetch-timeout only bounds stalls after connect (the job's timeout-minutes cap remains the outer bound)"
exec npm ci --prefer-offline --no-audit \
  --fetch-timeout="$NPM_FETCH_TIMEOUT_MS" --fetch-retries="$NPM_FETCH_RETRIES" "$@"
