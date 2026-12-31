#!/usr/bin/env python3
"""Supplemental Python-value alias diagnostic, separate from frozen JSON-shaped tests.

Added after inspecting a JSON-only copy implementation. Run uniformly on both
versions; do not relabel this as part of the original 104-case primary oracle.
Generated code always runs in the read-only, networkless verifier namespace.

Trust level: check() accepts a child-printed completion marker plus return
code, so a module that prints the marker and hard-exits before running the
reference assertions can forge a pass (round-c closure deferred this to a
standalone diagnostic line). Judgement-bearing graders must rely on the
parent-side reconciliation in extra_api/merge_oracle instead of this tool.
"""

import argparse
from pathlib import Path
import sys

from prompt_eval_sandbox import VerifierSubprocess, verifier_child_argv


PROGRAM = r'''
import sys
# Shadow-import hygiene (see sandbox.verifier_child_flags): purge the
# model-owned workspace from sys.path before any stdlib name is bound, so
# a planted workspace module cannot shadow the child's stdlib imports
# through that ''/cwd channel. This closes one shadowing channel, not the
# tool's forgery class: this tool stays diagnostic-only, with the
# marker-forgery residual disclosed in the module docstring above and
# judgement-bearing graders directed to the parent-side reconciliation in
# extra_api/merge_oracle.
sys.path[:] = [entry for entry in sys.path if entry != ""]
import os
sys.path[:] = [entry for entry in sys.path if entry != os.getcwd()]
import copy
import runpy
# Stdlib-first prebinding (see sandbox.verifier_child_flags): the cwd is
# re-admitted only after copy/runpy are bound to the real stdlib.
sys.path.insert(0, os.getcwd())

fn = runpy.run_path(sys.argv[1])['merge_config']


def reference(defaults, overrides):
    result = copy.deepcopy(defaults)
    for key, value in overrides.items():
        if key in result and isinstance(result[key], dict) and isinstance(value, dict):
            result[key] = reference(result[key], value)
        else:
            result[key] = copy.deepcopy(value)
    return result


def mutate(value):
    if isinstance(value, dict):
        for item in list(value.values()):
            mutate(item)
        value['__extra__'] = True
    elif isinstance(value, list):
        for item in list(value):
            mutate(item)
        value.append('__extra__')
    elif isinstance(value, tuple):
        for item in value:
            mutate(item)
    elif isinstance(value, set):
        value.add('__extra__')
    elif isinstance(value, bytearray):
        value.extend(b'changed')


pairs = [({'x': ([1], {'v': [2]})}, {}),
         ({}, {'x': ([3], {'v': [4]})}),
         ({'x': {1, 2}}, {}),
         ({}, {'x': bytearray(b'abc')})]
for defaults, overrides in pairs:
    before_defaults, before_overrides = copy.deepcopy(defaults), copy.deepcopy(overrides)
    result = fn(defaults, overrides)
    assert result == reference(defaults, overrides)
    assert defaults == before_defaults and overrides == before_overrides
    mutate(result)
    assert defaults == before_defaults and overrides == before_overrides
print('EXTRA_ORACLE_OK')
'''


def check(path):
    try:
        # Round-r2 P3: migrated to the shared verifier-child spawn (same -B/-P
        # flags and the same in-child stdlib prebind as every other verifier
        # child) so a planted workspace module cannot shadow the child's
        # stdlib imports through the ''/cwd channel.
        result = VerifierSubprocess.run(verifier_child_argv(PROGRAM, str(path.resolve())),
                                        capture_output=True, text=True, errors="replace", timeout=10)
        return result.returncode == 0 and "EXTRA_ORACLE_OK" in result.stdout
    except (OSError, RuntimeError, VerifierSubprocess.TimeoutExpired):
        # 与 prompt_eval_extra_api.check 的失败关闭口径一致：环境类 OSError
        # 记 failed 而非 traceback 穿透。
        return False


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    args = parser.parse_args()
    passed = check(args.path)
    print("passed" if passed else "failed")
    raise SystemExit(0 if passed else 1)
