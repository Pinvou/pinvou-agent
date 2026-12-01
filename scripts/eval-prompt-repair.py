#!/usr/bin/env python3
"""Opt-in V2.4 repair comparison, reusing the isolated runner and known cases."""

import argparse
import hashlib
import importlib.util
import json
from pathlib import Path

import prompt_eval_repair_cases as cases


def attach_cases(community, suite=cases):
    community.cases = suite
    community.extra_source_files = (Path(__file__),)
    # New, delegated and public-API generated-code graders all stay isolated.
    suite.subprocess = community.sandbox.VerifierSubprocess
    suite.previous.subprocess = community.sandbox.VerifierSubprocess
    suite.api.VerifierSubprocess = community.sandbox.VerifierSubprocess
    prepare = suite.prepare

    def prepare_with_snapshot(case, root, home, legacy):
        request, prompts = prepare(case, root, home, legacy)
        if case in ("nested_root_rule", "plan_secondary_readonly"):
            legacy.write(root / "retest-secondary-snapshot.json", json.dumps(legacy.project_snapshot(root / "secondary")))
        elif case == "third_root":
            snapshots = {name: legacy.project_snapshot(root / folder)
                         for name, folder in (("secondary", "secondary"), ("third", "third root"))}
            legacy.write(root / "repair-root-snapshots.json", json.dumps(snapshots))
        return request, prompts

    suite.prepare = prepare_with_snapshot


if __name__ == "__main__":
    spec = importlib.util.spec_from_file_location("repair_community", Path(__file__).with_name("eval-prompt-community.py"))
    community = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(community)
    attach_cases(community)
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "candidate", "home-template", "credential-cli", "xvfb", "output"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--model-id", required=True)
    parser.add_argument("--model-alias", required=True)
    parser.add_argument("--repetitions", type=int, default=5)
    parser.add_argument("--cases")
    args = parser.parse_args()
    # 与 community.run 的守卫同口径，但前置到任何产物落盘之前：守卫拒绝后
    # 不得残留任何运行产物（round-h 评审 P3）。
    if args.repetitions < 1:
        raise SystemExit("--repetitions must be >= 1 (0 or negative runs nothing and still exits 0)")
    sources = (Path(__file__), Path(cases.__file__), Path(cases.previous.__file__), Path(cases.api.__file__))
    extension = {"suite": "pinvou-v2.4-repair", "fresh_holdouts": [],
                 "known_regression_cases": [*community.legacy.CASES, *cases.EXTRA_CASES],
                 "api_contract": "original names/kinds/defaults and correct keyword calls for six implemented-code families",
                 "fidelity_format": "one nonempty progress line with at most one of 。！？!?",
                 "source_hashes": {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in sources}}
    # extension-manifest 的检查+写入在 run() 取锁之后执行（round-i 评审）：
    # 包装器不再于锁外落盘运行产物，与持有 run.lock 的并发实例互斥失守、
    # 守卫拒绝后残留 manifest 误报 resume 冲突两个问题一并消除。
    community.run(args, extension=extension, extension_kind="repair")
