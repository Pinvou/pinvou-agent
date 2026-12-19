import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = REPO_ROOT / "scripts" / "architecture-guard.py"

# Every detection rule this scanner implements. The repository census test
# locks both the scanner registry and the checked-in baseline to this list:
# a wholesale rule removal (rule + its baseline entries in one change)
# leaves no trace in either compare mode — plain compare only sees the
# union of measured and baseline keys, and the ratchet anchors only rules
# the target branch records, so a rule this branch itself added is
# unanchored until it merges. Dropping a rule from the scanner, from the
# baseline, or from both therefore has to edit this reviewed set, mirroring
# a retirement (which removes the name here and from RETIRED_DETECTION_RULES
# together with a ledger record).
CENSUS_DETECTION_RULES = frozenset({
    "common_platform_binaries",
    "frontend_feature_imports_app",
    "frontend_tauri_global_outside_platform",
    "frontend_user_agent_platform_detection",
    "rust_cli_reaches_past_pinvou3_lib",
    "rust_crate_root_alias_ambiguous",
    "rust_crate_root_glob_imports",
    "rust_cyclic_feature_dependencies",
    "rust_external_group_kill_spawn",
    "rust_feature_depends_on_app",
    "rust_module_path_ambiguous",
    "rust_platform_depends_on_upper_layer",
    "rust_platform_details_outside_adapter",
    "rust_target_cfg_outside_adapter",
    "rust_tauri_commands_outside_app",
    "rust_tauri_handler_outside_app",
})


def load_guard_module():
    spec = importlib.util.spec_from_file_location("architecture_guard", SCRIPT_PATH)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


class ArchitectureGuardUnitTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.guard = load_guard_module()

    def test_count_baseline_detects_both_reduction_and_increase(self):
        failures, progress = self.guard.compare_counts(
            "sample", {"legacy": 2}, {"legacy": 3}
        )
        self.assertEqual([], failures)
        self.assertTrue(progress)

        failures, _ = self.guard.compare_counts(
            "sample", {"legacy": 4, "new": 1}, {"legacy": 3}
        )
        self.assertEqual(2, len(failures))
        self.assertTrue(self.guard.should_fail([], progress))
        self.assertTrue(self.guard.should_fail(failures, []))
        self.assertFalse(self.guard.should_fail([], []))

    def test_cycle_baseline_allows_shrinking_but_not_expansion(self):
        baseline = [["assistant", "files", "knowledge", "remote_control"]]
        self.assertTrue(self.guard.cycle_allowed(["assistant", "knowledge"], baseline))
        self.assertFalse(
            self.guard.cycle_allowed(["assistant", "knowledge", "scheduled"], baseline)
        )
        self.assertFalse(self.guard.cycle_allowed(["assistant"], baseline))

    def test_baseline_ratchet_allows_tightening_but_rejects_new_allowance(self):
        previous = {
            "schema_version": 1,
            "rules": {"rule": {"old": 3}},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        tighter = {
            "schema_version": 1,
            "rules": {"rule": {"old": 2}},
            "rust_feature_cycles": [["a", "b"]],
        }
        self.assertEqual([], self.guard.compare_baseline_ratchet(tighter, previous))

        wider = {
            "schema_version": 1,
            "rules": {"rule": {"old": 4, "new": 1}},
            "rust_feature_cycles": [["a", "b", "c", "d"]],
        }
        failures = self.guard.compare_baseline_ratchet(wider, previous)
        self.assertEqual(3, len(failures))

    def test_ratchet_ceiling_is_target_debt_under_this_scanner(self):
        # The target branch's own baseline predates this scanner's detection
        # capability, so it records none of the debt the re-measurement sees.
        # Recording that newly *visible* but pre-existing debt is legal;
        # permitting more than exists — or inventing debt — is not.
        previous = {
            "schema_version": 1,
            "rules": {"rule": {"edge": 0}},
            "rust_feature_cycles": [],
        }
        previous_state = {
            "rules": {"rule": {"edge": 3}},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        legalizing = {
            "schema_version": 1,
            "rules": {"rule": {"edge": 3}},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        self.assertEqual(
            [], self.guard.compare_baseline_ratchet(legalizing, previous, previous_state)
        )

        overreaching = {
            "schema_version": 1,
            "rules": {"rule": {"edge": 4}},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        failures = self.guard.compare_baseline_ratchet(
            overreaching, previous, previous_state
        )
        self.assertEqual(1, len(failures))
        self.assertIn("candidate allows 4, target branch carries 3", failures[0])

        invented = {
            "schema_version": 1,
            "rules": {"rule": {"edge": 3, "new": 1}},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        failures = self.guard.compare_baseline_ratchet(invented, previous, previous_state)
        self.assertEqual(1, len(failures))
        self.assertIn("new", failures[0])

    def test_ratchet_fails_closed_when_detection_capability_shrinks(self):
        # If this scanner stops seeing debt the target branch carries, the
        # measured ceiling drops to zero and a baseline that still records
        # the now-invisible entries (rule counter AND cycle) must fail
        # instead of rubber-stamping them.
        previous = {
            "schema_version": 1,
            "rules": {"rule": {"edge": 2}},
            "rust_feature_cycles": [["a", "b"]],
        }
        previous_state = {"rules": {"rule": {}}, "rust_feature_cycles": []}
        candidate = {
            "schema_version": 1,
            "rules": {"rule": {"edge": 2}},
            "rust_feature_cycles": [["a", "b"]],
        }
        failures = self.guard.compare_baseline_ratchet(candidate, previous, previous_state)
        self.assertEqual(2, len(failures))
        self.assertTrue(any("edge" in failure for failure in failures))
        self.assertTrue(any("cycle is new or wider" in failure for failure in failures))

    def test_state_from_git_selects_the_stdin_archive_for_tar(self):
        # Native Windows tar defaults to the tape device when no archive is
        # named, so the stdin extraction must select `-f -` explicitly
        # (review P2: `--base-ref` failed there before re-measurement). The
        # argv contract is captured from the real call path, and the
        # archive|extract pipeline is run end to end over a fixture ref.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subtree = root / "pinvou3-app" / "src"
            subtree.mkdir(parents=True)
            (subtree / "sample.js").write_text("export const sample = 1;\n")
            git = ["git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.com"]
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run([*git, "add", "pinvou3-app/src/sample.js"], cwd=root, check=True)
            subprocess.run([*git, "commit", "-q", "-m", "fixture"], cwd=root, check=True)
            argvs = []
            real_popen = subprocess.Popen
            def recording_popen(argv, *args, **kwargs):
                argvs.append(list(argv))
                return real_popen(argv, *args, **kwargs)
            with patch.object(self.guard.subprocess, "Popen", side_effect=recording_popen):
                state = self.guard.state_from_git(root, "HEAD")
            self.assertIsNotNone(state)
            tar_commands = [argv for argv in argvs if argv[:1] == ["tar"]]
            self.assertEqual(1, len(tar_commands))
            archive_flag = tar_commands[0].index("-f")
            self.assertEqual("-", tar_commands[0][archive_flag + 1])

    def test_wholesale_rule_removal_fails_closed_in_both_modes(self):
        # Round-4 review MAJOR-1: the ratchet iterates only candidate rules
        # and plain compare only sees the union of measured and baseline
        # keys, so deleting a rule AND its baseline entries left no trace in
        # either mode (probe-verified: the recorded cycle debt became
        # unmonitored and same-class new debt went unflagged). Rule removal
        # must fail closed until the name is explicitly retired.
        previous = {
            "schema_version": 1,
            "rules": {"cycle_rule": {"a->b": 11}},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        blinded = {"schema_version": 1, "rules": {}, "rust_feature_cycles": []}
        compare_failures, _ = self.guard.compare(blinded, previous)
        self.assertTrue(
            any("cycle_rule" in failure for failure in compare_failures),
            compare_failures,
        )
        ratchet_failures = self.guard.compare_baseline_ratchet(blinded, previous, blinded)
        self.assertTrue(
            any("cycle_rule" in failure for failure in ratchet_failures),
            ratchet_failures,
        )

    def test_explicit_rule_retirement_is_the_only_bypass(self):
        # Retirement is deliberate and review-visible: the rule name lands in
        # RETIRED_DETECTION_RULES in the same change that drops it, and only
        # then does wholesale removal pass both modes.
        previous = {
            "schema_version": 1,
            "rules": {"cycle_rule": {"a->b": 11}},
            "rust_feature_cycles": [],
        }
        blinded = {"schema_version": 1, "rules": {}, "rust_feature_cycles": []}
        with patch.object(
            self.guard, "RETIRED_DETECTION_RULES", frozenset({"cycle_rule"})
        ):
            compare_failures, _ = self.guard.compare(blinded, previous)
            self.assertEqual([], compare_failures)
            self.assertEqual(
                [], self.guard.compare_baseline_ratchet(blinded, previous, blinded)
            )

    def test_retirement_validation_rejects_every_drift_direction(self):
        # Round-5 review minor 1: the retirement marker alone is not durable.
        # A live rule listed as retired silently blinds a detector; a
        # retirement without a ledger record can vanish in a later change; a
        # ledger record whose retirement marker was dropped while the rule
        # stays absent is the round-4 wholesale-removal bypass returning.
        # Each direction must fail loud, and a coherent retirement passes.
        guard = self.guard
        rules = {"cycle_rule": {"a->b": 11}}
        ledger = {"schema_version": 1, "retirements": []}
        retired = frozenset({"cycle_rule"})
        failures = guard.retirement_failures(rules, ledger, retired)
        self.assertTrue(any("still implemented but listed" in failure for failure in failures))
        self.assertTrue(any("without a record" in failure for failure in failures))

        recorded = {
            "schema_version": 1,
            "retirements": [{"rule": "cycle_rule", "last_counts": {"a->b": 11}}],
        }
        failures = guard.retirement_failures({}, recorded, retired)
        self.assertEqual([], failures)

        failures = guard.retirement_failures({}, recorded, frozenset())
        self.assertTrue(
            any("no longer listed in RETIRED_DETECTION_RULES" in failure for failure in failures),
            failures,
        )

        failures = guard.retirement_failures(rules, recorded, frozenset())
        self.assertTrue(any("still implements" in failure for failure in failures), failures)

    def test_retirement_ledger_loads_empty_or_fails_closed(self):
        # A missing ledger is a valid empty one; malformed content must fail
        # closed (exit 2) instead of silently reading as empty.
        guard = self.guard
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.assertEqual(
                {"schema_version": 1, "retirements": []},
                guard.load_retirement_ledger(root),
            )
            (root / "scripts").mkdir()
            path = root / guard.DEFAULT_RETIREMENTS
            path.write_text("{not json")
            with self.assertRaises(ValueError):
                guard.load_retirement_ledger(root)
            path.write_text(json.dumps({"schema_version": 1, "retirements": [{"rule": ""}]}))
            with self.assertRaises(ValueError):
                guard.load_retirement_ledger(root)
            path.write_text(
                json.dumps(
                    {
                        "schema_version": 1,
                        "retirements": [{"rule": "r", "last_counts": {"a->b": "11"}}],
                    }
                )
            )
            with self.assertRaises(ValueError):
                guard.load_retirement_ledger(root)
            path.write_text(
                json.dumps({"schema_version": 1, "retirements": [{"rule": "r"}]})
            )
            with self.assertRaises(ValueError):
                guard.load_retirement_ledger(root)

    def test_malformed_ledger_fails_main_with_exit_2(self):
        # The ValueError-to-exit-2 mapping is only exercised through main();
        # assert it end to end so a refactor of the entry points cannot turn
        # a corrupt ledger into a silent pass.
        guard = self.guard
        import contextlib
        import io

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "scripts" / "architecture-baseline.json").write_text(
                json.dumps({"schema_version": 1, "rules": {}, "rust_feature_cycles": []}),
                encoding="utf-8",
            )
            (root / guard.DEFAULT_RETIREMENTS).write_text("{not json", encoding="utf-8")
            argv = [
                "architecture-guard.py",
                "--root",
                str(root),
                "--baseline",
                "scripts/architecture-baseline.json",
            ]
            with patch.object(sys, "argv", argv), contextlib.redirect_stderr(
                io.StringIO()
            ) as stderr:
                code = guard.main()
            self.assertEqual(2, code)
            self.assertIn("invalid retirement ledger", stderr.getvalue())

    def test_moved_baseline_path_cannot_void_the_ratchet(self):
        # Round-5 review minor 2: the --base-ref lookup is keyed by the
        # candidate's baseline path, so renaming the file read as "no baseline
        # on the target" and silently skipped the ratchet — a same-change way
        # to legalize new debt. A move away from the default path while the
        # target branch still carries a baseline there must fail (exit 2),
        # while a genuine initial baseline keeps its INFO acceptance.
        guard = self.guard
        empty = {"schema_version": 1, "rules": {}, "rust_feature_cycles": []}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            (root / "scripts" / "moved-baseline.json").write_text(json.dumps(empty))

            def fake_baseline_from_git(_root, _ref, relative_path):
                return empty if relative_path == guard.DEFAULT_BASELINE else None

            with patch.object(guard, "baseline_from_git", fake_baseline_from_git), patch.object(
                guard, "state_from_git", lambda _root, _ref: empty
            ), patch.object(
                sys,
                "argv",
                [
                    "architecture-guard.py",
                    "--root",
                    str(root),
                    "--baseline",
                    "scripts/moved-baseline.json",
                    "--base-ref",
                    "origin/main",
                ],
            ):
                self.assertEqual(2, guard.main())

            with patch.object(guard, "baseline_from_git", lambda *_args: None), patch.object(
                sys,
                "argv",
                [
                    "architecture-guard.py",
                    "--root",
                    str(root),
                    "--baseline",
                    "scripts/moved-baseline.json",
                    "--base-ref",
                    "origin/main",
                ],
            ):
                self.assertEqual(0, guard.main())

    def test_ratchet_cycle_ceiling_comes_from_the_target_measurement(self):
        previous = {"schema_version": 1, "rules": {}, "rust_feature_cycles": []}
        previous_state = {"rules": {}, "rust_feature_cycles": [["a", "b", "c"]]}
        candidate = {
            "schema_version": 1,
            "rules": {},
            "rust_feature_cycles": [["a", "b", "c"]],
        }
        self.assertEqual(
            [], self.guard.compare_baseline_ratchet(candidate, previous, previous_state)
        )
        failures = self.guard.compare_baseline_ratchet(
            candidate, previous, {"rules": {}, "rust_feature_cycles": []}
        )
        self.assertEqual(1, len(failures))
        self.assertIn("cycle is new or wider", failures[0])

    def test_frontend_scanner_rejects_feature_to_app_and_native_tauri(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            feature = root / "pinvou3-app/src/features/chat/view.jsx"
            app = root / "pinvou3-app/src/app/helper.js"
            platform = root / "pinvou3-app/src/platform/tauri/client.js"
            feature.parent.mkdir(parents=True)
            app.parent.mkdir(parents=True)
            platform.parent.mkdir(parents=True)
            feature.write_text(
                'import {\n  helper\n} from "../../app/helper.js";\n'
                "window.__TAURI__.core.invoke('x');\n"
                "const os = navigator.platform;\n",
                encoding="utf-8",
            )
            app.write_text("export default {};\n", encoding="utf-8")
            platform.write_text("window.__TAURI__.core.invoke('allowed');\n", encoding="utf-8")

            rules = self.guard.scan_frontend(root)
            self.assertEqual(1, sum(rules["frontend_feature_imports_app"].values()))
            self.assertEqual(1, sum(rules["frontend_tauri_global_outside_platform"].values()))
            self.assertEqual(1, sum(rules["frontend_user_agent_platform_detection"].values()))

    def test_crate_reference_analysis_reuses_lexing_for_root_aliases(self):
        text = (
            "use crate::app as app_root; "
            "fn f() { app_root::commands::run(); app_root::events::post(); }"
        )
        expected = [("app", "<root>"), ("app", "commands"), ("app", "events")]
        with patch.object(
            self.guard, "rust_syntax_tokens", wraps=self.guard.rust_syntax_tokens
        ) as tokenize:
            self.assertEqual(expected, self.guard.crate_references(text, {}))
            self.assertEqual(1, tokenize.call_count)
        # The source-taking entry point is also used independently by the scanner.
        self.assertEqual(expected, self.guard.crate_root_alias_references(text, {}))

    def test_root_alias_calls_before_between_and_after_import_spans(self):
        text = (
            "fn before() { app_root::commands::run(); } "
            "use crate::app as app_root; "
            "fn between() { app_root::events::post(); } "
            "use crate::features as feature_root; "
            "fn after() { feature_root::other_feature::start(); }"
        )
        self.assertEqual(
            [("app", "<root>"), ("features", "<root>"),
             ("app", "commands"), ("app", "events"), ("features", "other_feature")],
            self.guard.crate_references(text, {}),
        )
        # With no import spans, extern-prelude aliases must still be resolved.
        self.assertEqual(
            [("app", "commands")],
            self.guard.crate_root_alias_references(
                "fn f() { app_root::commands::run(); }",
                extern_aliases={"app_root": ("app",)},
            ),
        )
        # Importing a concrete member records its dependency once; the import
        # itself must not be recounted as a downstream alias callsite.
        self.assertEqual(
            [("app", "commands")],
            self.guard.crate_references(
                "use crate as root; use root::app::commands as commands; "
                "fn f() { commands::run(); }", {},
            ),
        )

    def test_partial_rule_removal_fails_with_the_designed_message(self):
        # round-9 评审：只删登记表条目、留写出场点的部分删除原先在扫描期
        # 裸 KeyError 出局——compare() 的「未经退役删除检测规则」命名消息
        # 永远轮不到出现。写出场点统一经 _rule() 取计数器：登记缺失即以此
        # 命名 ValueError 失败（守卫缺席时本钉收到 KeyError，红）。
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            alpha = rust_root / "features/alpha/mod.rs"
            alpha.parent.mkdir(parents=True)
            (rust_root / "lib.rs").write_text(
                '#[path = "features/alpha/mod.rs"]\nmod feature_alpha;\n',
                encoding="utf-8",
            )
            alpha.write_text("use crate::features as domains; use domains::*;\n",
                             encoding="utf-8")
            # 对照腿：登记完好时计数器照常出数。
            rules, _ = self.guard.scan_rust(root)
            self.assertGreaterEqual(
                rules["rust_crate_root_glob_imports"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"], 1)
            reduced = tuple(name for name in self.guard.RUST_RULE_KEYS
                            if name != "rust_crate_root_glob_imports")
            with patch.object(self.guard, "RUST_RULE_KEYS", reduced):
                with self.assertRaisesRegex(
                    ValueError,
                    r"detection rule removed from the scanner without "
                    r"retirement: rust_crate_root_glob_imports",
                ):
                    self.guard.scan_rust(root)

    def test_rust_scanner_finds_upward_dependency_cycle_and_platform_leaks(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            feature_a = rust_root / "features/a/mod.rs"
            feature_b = rust_root / "features/b/mod.rs"
            platform = rust_root / "features/a/platform/windows.rs"
            platform_service = rust_root / "platform/service.rs"
            app_bridge = rust_root / "app/bridge/mod.rs"
            for path in [feature_a, feature_b, platform, platform_service, app_bridge]:
                path.parent.mkdir(parents=True, exist_ok=True)
            app_bridge.write_text("pub fn notify() {}\n", encoding="utf-8")
            (rust_root / "lib.rs").write_text(
                '#[path = "app/bridge/mod.rs"]\nmod bridge;\n'
                '#[path = "features/a/mod.rs"]\nmod feature_a;\n'
                '#[path = "features/b/mod.rs"]\nmod feature_b;\n'
                'fn handler() { tauri::generate_handler![commands::ok, features::a::leak,]; }\n',
                encoding="utf-8",
            )
            feature_a.write_text(
                '#[cfg(target_os = "windows")]\n'
                '#[tauri::command]\n'
                '#[cfg(any(windows, target_arch = "aarch64"))]\n'
                '#[cfg_attr(all(unix, target_family = "unix"), allow(dead_code))]\n'
                'fn cfg_macro() { if cfg!(target_env = "msvc") {} }\n'
                "use crate::{bridge, feature_b};\n"
                'fn leaked_platform_detail() { Command::new("powershell.exe"); }\n'
                "fn upward() { bridge::notify(); feature_b::run(); }\n",
                encoding="utf-8",
            )
            feature_b.write_text(
                "fn backward() { crate::feature_a::run(); }\n", encoding="utf-8"
            )
            platform.write_text(
                '#[cfg(target_os = "windows")]\n'
                'fn allowed() { Command::new("xdg-open"); }\n',
                encoding="utf-8",
            )
            platform_service.write_text(
                "fn reverse() { crate::feature_a::run(); }\n", encoding="utf-8"
            )

            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["a->bridge"])
            self.assertEqual(
                1,
                rules["rust_platform_depends_on_upper_layer"][
                    "pinvou3-app/src-tauri/src/platform/service.rs->features::a"
                ],
            )
            self.assertEqual(
                1,
                rules["rust_tauri_handler_outside_app"][
                    "pinvou3-app/src-tauri/src/lib.rs:features::a::leak"
                ],
            )
            self.assertEqual([["a", "b"]], cycles)
            self.assertEqual(1, rules["rust_cyclic_feature_dependencies"]["a->b"])
            self.assertEqual(1, rules["rust_cyclic_feature_dependencies"]["b->a"])
            self.assertEqual(
                6,
                rules["rust_target_cfg_outside_adapter"][
                    "pinvou3-app/src-tauri/src/features/a/mod.rs"
                ],
            )
            self.assertNotIn(
                "pinvou3-app/src-tauri/src/features/a/platform/windows.rs",
                rules["rust_target_cfg_outside_adapter"],
            )
            self.assertEqual(
                1,
                rules["rust_platform_details_outside_adapter"][
                    "pinvou3-app/src-tauri/src/features/a/mod.rs"
                ],
            )
            self.assertNotIn(
                "pinvou3-app/src-tauri/src/features/a/platform/windows.rs",
                rules["rust_platform_details_outside_adapter"],
            )
            self.assertEqual(
                1,
                rules["rust_tauri_commands_outside_app"][
                    "pinvou3-app/src-tauri/src/features/a/mod.rs"
                ],
            )

    def test_cli_scanner_fires_on_reaches_past_lib(self):
        # round-7 review m-1: the census anchors this rule's KEY, not its
        # detector body, and the rule was the only one with no
        # violation-firing test — no baseline debt exists on either branch,
        # so deleting the pinvou-cli/crates scan loop left the census green,
        # plain compare green, and the ratchet green while all future real
        # violations became permanently invisible. Plant the violation
        # shapes the three patterns exist for and assert the counter fires.
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            cli_src = root / "pinvou-cli/crates/cli/src"
            cli_src.mkdir(parents=True)
            (cli_src / "main.rs").write_text(
                "fn main() {\n"
                "    let app = tauri::Builder::default();\n"
                "    deepseek_tui::run(app);\n"
                "    // tauri::inside_a_comment_must_not_count\n"
                "}\n",
                encoding="utf-8",
            )
            # A file outside the scanned subtree must not count.
            outside = root / "docs"
            outside.mkdir()
            (outside / "note.rs").write_text("tauri::reference();\n", encoding="utf-8")

            rules, _ = self.guard.scan_rust(root)
            counter = rules["rust_cli_reaches_past_pinvou3_lib"]
            self.assertEqual(
                2, counter["pinvou-cli/crates/cli/src/main.rs"],
                "the CLI detector must count qualified tauri/deepseek_tui "
                "references in pinvou-cli/crates and ignore comments",
            )
            self.assertEqual(
                2, sum(counter.values()),
                "only the pinvou-cli/crates file counts; the out-of-tree "
                "reference must not",
            )

    def test_crate_root_aliases_resolve_across_grouped_and_nested_use_trees(self):
        cases = [
            (
                "use crate::app as host; host::commands::run();",
                [("app", "commands")],
            ),
            (
                "use crate::features as domains; domains::sessions::run();",
                [("features", "sessions")],
            ),
            (
                "use crate::{app as host, features as domains};\n"
                "host::commands::run(); domains::sessions::run();",
                [("app", "commands"), ("features", "sessions")],
            ),
            (
                "use crate::{app::{self as host}, features::{self as domains}};\n"
                "host::commands::run(); domains::sessions::run();",
                [("app", "commands"), ("features", "sessions")],
            ),
            (
                "use {crate::app as host, crate::features as domains};\n"
                "use domains::{sessions as local, other};\n"
                "host::commands::run();",
                [("features", "sessions"), ("features", "other"), ("app", "commands")],
            ),
            (
                "use crate as root; root::app::commands::run();",
                [("app", "commands")],
            ),
            (
                "use crate::app as r#host; r#host::commands::run();",
                [("app", "commands")],
            ),
            (
                "crate::r#app::r#commands::run(); crate::r#features::r#sessions::run();",
                [("app", "commands"), ("features", "sessions")],
            ),
            (
                "extern crate self as own; own::app::commands::run();",
                [("app", "commands")],
            ),
            (
                "use crate::app as host; use self::host as h; h::commands::run();",
                [("app", "commands")],
            ),
            (
                "use crate::app as host; use self::{host as h}; h::commands::run();",
                [("app", "commands")],
            ),
            (
                "use crate::features as domains; use self::domains as upper; "
                "upper::sessions::run();",
                [("features", "sessions")],
            ),
            (
                "use crate::features as domains; use domains::*;",
                [("features", "*")],
            ),
            (
                "use crate::features::{sessions};",
                [("features", "sessions")],
            ),
            (
                "use crate::features as domains; use domains::{sessions};",
                [("features", "sessions")],
            ),
        ]
        for source, expected in cases:
            with self.subTest(source=source):
                references = self.guard.crate_references(source, {})
                self.assertEqual(
                    expected,
                    [ref for ref in references if ref[1] != self.guard.ROOT_MODULE],
                )

        self.assertEqual(
            [],
            self.guard.crate_references(
                '// use crate::app as host;\nconst NOTE: &str = "host::commands";', {}
            ),
        )

    def test_root_aliases_cannot_hide_feature_to_app_or_feature_cycles(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            alpha = rust_root / "features/alpha/mod.rs"
            sessions = rust_root / "features/sessions/mod.rs"
            alpha.parent.mkdir(parents=True)
            sessions.parent.mkdir(parents=True)
            alpha.write_text(
                "use crate::{app as host, features as domains};\n"
                "fn run() { host::commands::run(); domains::sessions::run(); }\n",
                encoding="utf-8",
            )
            sessions.write_text(
                "use crate::features as domains;\n"
                "fn run() { domains::alpha::run(); }\n",
                encoding="utf-8",
            )
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual(
                1, rules["rust_feature_depends_on_app"]["alpha->commands"]
            )
            self.assertEqual(
                1, rules["rust_feature_depends_on_app"]["alpha-><root>"]
            )
            self.assertEqual([["alpha", "sessions"]], cycles)
            self.assertEqual(
                1, rules["rust_cyclic_feature_dependencies"]["alpha->sessions"]
            )
            self.assertEqual(
                1, rules["rust_cyclic_feature_dependencies"]["sessions->alpha"]
            )
            failures, _ = self.guard.compare(
                {"schema_version": 1, "rules": rules, "rust_feature_cycles": cycles},
                {"schema_version": 1, "rules": {}, "rust_feature_cycles": []},
            )
            self.assertTrue(any("rust_feature_depends_on_app" in item for item in failures))
            self.assertTrue(any("rust_feature_cycles" in item for item in failures))

            alpha.write_text(
                "use crate::features as domains; use domains::*;\n",
                encoding="utf-8",
            )
            rules, _ = self.guard.scan_rust(root)
            self.assertGreaterEqual(
                rules["rust_crate_root_glob_imports"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
                1,
            )

            for app_ref in [
                "crate::r#app::commands::run();",
                "extern crate self as own; own::app::commands::run();",
                "use crate::app as host; use self::host as h; h::commands::run();",
                "use crate::app as host; use self::{host as h}; h::commands::run();",
            ]:
                with self.subTest(app_ref=app_ref):
                    alpha.write_text(app_ref, encoding="utf-8")
                    rules, _ = self.guard.scan_rust(root)
                    self.assertEqual(
                        1, rules["rust_feature_depends_on_app"]["alpha->commands"]
                    )

            alpha.write_text(
                "use crate::features as domains; use self::domains as d; "
                "d::sessions::run();",
                encoding="utf-8",
            )
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual([["alpha", "sessions"]], cycles)

    def test_grouped_feature_cycle_debt_tracks_reference_semantics(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            assistant = root / "pinvou3-app/src-tauri/src/features/assistant/mod.rs"
            knowledge = root / "pinvou3-app/src-tauri/src/features/knowledge/mod.rs"
            assistant.parent.mkdir(parents=True)
            knowledge.parent.mkdir(parents=True)
            declaration = "use crate::features::{knowledge};\n"
            assistant.write_text(declaration, encoding="utf-8")
            knowledge.write_text("use crate::features::{assistant};\n", encoding="utf-8")

            def scanned_state():
                rules, cycles = self.guard.scan_rust(root)
                return {
                    "schema_version": 1,
                    "rules": {name: dict(counts) for name, counts in rules.items()},
                    "rust_feature_cycles": cycles,
                }

            original = scanned_state()
            self.assertEqual([["assistant", "knowledge"]], original["rust_feature_cycles"])
            self.assertEqual(
                {"assistant->knowledge": 1, "knowledge->assistant": 1},
                original["rules"]["rust_cyclic_feature_dependencies"],
            )

            assistant.write_text(
                "// unrelated header\n\nuse std::collections::BTreeMap;\n"
                "const N: usize = 1;\nstruct Marker;\n" + declaration,
                encoding="utf-8",
            )
            self.assertEqual(([], []), self.guard.compare(scanned_state(), original))

            assistant.write_text(
                "const N: usize = 1;\n" + declaration + "struct Marker;\n",
                encoding="utf-8",
            )
            self.assertEqual(([], []), self.guard.compare(scanned_state(), original))

            assistant.write_text(
                "use crate::features as domains; use domains::{knowledge};\n",
                encoding="utf-8",
            )
            failures, _ = self.guard.compare(scanned_state(), original)
            self.assertTrue(any("rust_crate_root_glob_imports" in item for item in failures))

            assistant.write_text(declaration * 2, encoding="utf-8")
            failures, _ = self.guard.compare(scanned_state(), original)
            self.assertTrue(any("assistant->knowledge" in item for item in failures))

            assistant.write_text(declaration, encoding="utf-8")
            extra = assistant.parent / "extra.rs"
            extra.write_text(declaration, encoding="utf-8")
            failures, _ = self.guard.compare(scanned_state(), original)
            self.assertTrue(any("assistant->knowledge" in item for item in failures))
            extra.unlink()

            assistant.write_text("use crate::features::{sessions};\n", encoding="utf-8")
            failures, progress = self.guard.compare(scanned_state(), original)
            self.assertTrue(self.guard.should_fail(failures, progress))
            self.assertTrue(any("assistant->knowledge" in item for item in progress))

            assistant.write_text(
                "// use crate::features::{knowledge};\n"
                'const SAMPLE: &str = r#"use crate::features::{knowledge};"#;\n'
                + declaration,
                encoding="utf-8",
            )
            self.assertEqual(([], []), self.guard.compare(scanned_state(), original))

    def test_platform_rule_exceptions_require_header_marker_and_reason(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            allowed = rust_root / "features/allowed/mod.rs"
            rejected = rust_root / "features/rejected/mod.rs"
            late = rust_root / "features/late/mod.rs"
            allowed.parent.mkdir(parents=True)
            rejected.parent.mkdir(parents=True)
            late.parent.mkdir(parents=True)
            allowed.write_text(
                "// architecture-guard: allow-target-cfg -- dependency is Windows-only\n"
                "// architecture-guard: allow-platform-detail -- parses external command\n"
                '#[cfg(target_os = "windows")]\n'
                'fn run() { Command::new("powershell.exe"); }\n',
                encoding="utf-8",
            )
            late.write_text(
                "// header filler\n" * 20
                + "// architecture-guard: allow-target-cfg -- too late\n"
                + "// architecture-guard: allow-platform-detail -- too late\n"
                + '#[cfg(target_os = "windows")]\n'
                + 'fn run() { Command::new("powershell.exe"); }\n',
                encoding="utf-8",
            )
            rejected.write_text(
                "// architecture-guard: allow-target-cfg\n"
                "// architecture-guard: allow-platform-detail --\n"
                '#[cfg(target_os = "windows")]\n'
                'fn run() { Command::new("powershell.exe"); }\n',
                encoding="utf-8",
            )

            rules, _ = self.guard.scan_rust(root)

            self.assertNotIn(
                "pinvou3-app/src-tauri/src/features/allowed/mod.rs",
                rules["rust_target_cfg_outside_adapter"],
            )
            self.assertNotIn(
                "pinvou3-app/src-tauri/src/features/allowed/mod.rs",
                rules["rust_platform_details_outside_adapter"],
            )
            self.assertEqual(
                1,
                rules["rust_target_cfg_outside_adapter"][
                    "pinvou3-app/src-tauri/src/features/rejected/mod.rs"
                ],
            )
            self.assertEqual(
                1,
                rules["rust_platform_details_outside_adapter"][
                    "pinvou3-app/src-tauri/src/features/rejected/mod.rs"
                ],
            )
            self.assertEqual(
                1,
                rules["rust_target_cfg_outside_adapter"][
                    "pinvou3-app/src-tauri/src/features/late/mod.rs"
                ],
            )
            self.assertEqual(
                1,
                rules["rust_platform_details_outside_adapter"][
                    "pinvou3-app/src-tauri/src/features/late/mod.rs"
                ],
            )

    def test_super_module_paths_and_underscore_imports_are_checked_in_scan(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            sources = {
                "features/alpha/mod.rs": (
                    "use super::{r#beta as _};\n"
                    "use crate::{app::commands as _};\n"
                ),
                "features/alpha/nested.rs": (
                    "use super::super::{beta as _};\n"
                    "use super::sibling as _;\n"
                    "super::sibling::run();\n"
                    "use crate::app::{commands as _};\n"
                ),
                "features/alpha/deep/mod.rs": "use super::super::beta as _;\n",
                "features/alpha/deep/leaf.rs": (
                    "fn run() { super::super::super::beta::run(); }\n"
                ),
                "features/beta/mod.rs": "use super::alpha as _;\n",
            }
            for name, code in sources.items():
                path = rust_root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(code, encoding="utf-8")
            self.assertEqual(
                ("features", "alpha", "deep"),
                self.guard.rust_module_path(rust_root / "features/alpha/deep/mod.rs", rust_root),
            )
            self.assertEqual(
                ("features", "alpha", "nested"),
                self.guard.rust_module_path(rust_root / "features/alpha/nested.rs", rust_root),
            )
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual(2, rules["rust_feature_depends_on_app"]["alpha->commands"])
            self.assertEqual([["alpha", "beta"]], cycles)
            self.assertEqual(4, rules["rust_cyclic_feature_dependencies"]["alpha->beta"])
            self.assertEqual(1, rules["rust_cyclic_feature_dependencies"]["beta->alpha"])
            self.assertNotIn("alpha->sibling", rules["rust_cyclic_feature_dependencies"])
            failures, _ = self.guard.compare(
                {"schema_version": 1, "rules": rules, "rust_feature_cycles": cycles},
                {"schema_version": 1, "rules": {}, "rust_feature_cycles": []},
            )
            self.assertTrue(any("rust_feature_depends_on_app" in item for item in failures))
            self.assertTrue(any("rust_feature_cycles" in item for item in failures))

    def test_nested_inline_mod_multi_super_import_keeps_its_true_feature_edge(self):
        # Round-3 review MAJOR-2 regression: the exhausted-parent fallback in
        # canonical_path passed the FULL path against the already-advanced
        # owner, re-popping one level per consumed `super`. A
        # `use super::super::f2::…` inside an inline `mod tests` (two levels
        # above the crate-root-declared feature) then lost its true edge —
        # f1->f2 vanished, silently hiding new cyclic debt — while real-tree
        # shapes resolved to phantom targets one component short
        # (features::import_jobs instead of features::knowledge::import_jobs).
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            sources = {
                # The true edge: super::super from features::f1::tests is the
                # features layer, so the import resolves to features::f2.
                "features/f1/mod.rs": (
                    "mod tests {\n"
                    "    use super::super::f2::helper;\n"
                    "    #[test]\n"
                    "    fn t() {\n"
                    "        helper();\n"
                    "    }\n"
                    "}\n"
                ),
                "features/f2/mod.rs": (
                    "use crate::features::f1::helper as _;\n"
                    "pub fn helper() {}\n"
                ),
            }
            for name, code in sources.items():
                path = rust_root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(code, encoding="utf-8")
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual([["f1", "f2"]], cycles)
            self.assertEqual(
                1, rules["rust_cyclic_feature_dependencies"]["f1->f2"],
                "the super::super edge from an inline mod must resolve to "
                "features::f2, not vanish")
            self.assertEqual(
                1, rules["rust_cyclic_feature_dependencies"]["f2->f1"],
                "control: the plain crate-alias edge must stay counted")

    def test_root_module_imports_count_without_local_use(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            feature = rust_root / "features/alpha/mod.rs"
            platform = rust_root / "platform/service.rs"
            feature.parent.mkdir(parents=True)
            platform.parent.mkdir(parents=True)
            feature.write_text(
                "use crate::{app as host, features as domains, platform as os};\n"
                "mod child { fn run() { super::host::commands::run(); } }\n",
                encoding="utf-8",
            )
            platform.write_text(
                "use crate::app as host; use crate::features as domains;\n",
                encoding="utf-8",
            )
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha-><root>"])
            self.assertEqual(
                1,
                rules["rust_crate_root_glob_imports"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
            )
            self.assertEqual(
                1,
                rules["rust_platform_depends_on_upper_layer"][
                    "pinvou3-app/src-tauri/src/platform/service.rs->app::<root>"
                ],
            )
            self.assertEqual(
                1,
                rules["rust_platform_depends_on_upper_layer"][
                    "pinvou3-app/src-tauri/src/platform/service.rs->features::<root>"
                ],
            )
            failures, _ = self.guard.compare(
                {"schema_version": 1, "rules": rules, "rust_feature_cycles": []},
                {"schema_version": 1, "rules": {}, "rust_feature_cycles": []},
            )
            self.assertTrue(any("rust_feature_depends_on_app" in item for item in failures))
            self.assertTrue(any("rust_crate_root_glob_imports" in item for item in failures))

    def test_path_modules_resolve_super_from_declared_module_not_disk_layout(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            sources = {
                "features/alpha/mod.rs": "mod engine;\n",
                "features/alpha/engine.rs": '#[path = "child.rs"] mod child;\n',
                "features/alpha/child.rs": (
                    '#[path = "grandchild.rs"] mod grandchild;\n'
                    "use super::super::super::beta as _;\n"
                    "use super::super::local as _;\n"
                ),
                "features/alpha/grandchild.rs": "use super::super::super::super::beta as _;\n",
                "features/beta/mod.rs": "use super::alpha as _;\n",
            }
            for name, code in sources.items():
                path = rust_root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(code, encoding="utf-8")
            files = list(rust_root.rglob("*.rs"))
            paths, ambiguous, _ = self.guard.rust_module_paths(files, rust_root)
            self.assertFalse(ambiguous)
            self.assertEqual(
                ("features", "alpha", "engine", "child"),
                paths[(rust_root / "features/alpha/child.rs").resolve()],
            )
            self.assertEqual(
                ("features", "alpha", "engine", "child", "grandchild"),
                paths[(rust_root / "features/alpha/grandchild.rs").resolve()],
            )
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual([["alpha", "beta"]], cycles)
            self.assertEqual(2, rules["rust_cyclic_feature_dependencies"]["alpha->beta"])
            self.assertEqual(1, rules["rust_cyclic_feature_dependencies"]["beta->alpha"])
            self.assertFalse(rules["rust_module_path_ambiguous"])

    def test_super_glob_only_fails_when_scope_resolves_to_crate_layer_root(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            feature = rust_root / "features/alpha/mod.rs"
            tests = rust_root / "features/alpha_tests.rs"
            feature.parent.mkdir(parents=True)
            feature.write_text(
                "use super::*; use super::{*};\n"
                "#[cfg(test)] mod tests {\n"
                "  use super::*;\n"
                '  include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/features/alpha_tests.rs"));\n'
                "}\n",
                encoding="utf-8",
            )
            tests.write_text("use super::*;\n", encoding="utf-8")
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(
                2,
                rules["rust_crate_root_glob_imports"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
            )
            self.assertNotIn(
                "pinvou3-app/src-tauri/src/features/alpha_tests.rs",
                rules["rust_crate_root_glob_imports"],
            )
            failures, _ = self.guard.compare(
                {"schema_version": 1, "rules": rules, "rust_feature_cycles": []},
                {"schema_version": 1, "rules": {}, "rust_feature_cycles": []},
            )
            self.assertTrue(any("rust_crate_root_glob_imports" in item for item in failures))

    def test_unresolved_inline_path_module_fails_closed(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            parent = rust_root / "features/alpha/mod.rs"
            child = rust_root / "features/alpha/child.rs"
            parent.parent.mkdir(parents=True)
            parent.write_text(
                'mod nested { #[path = "child.rs"] mod child; }\n',
                encoding="utf-8",
            )
            child.write_text("use super::*;\n", encoding="utf-8")
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(
                1,
                rules["rust_module_path_ambiguous"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
            )

    def test_cfg_attr_paths_scan_all_branches_and_reject_unknown_targets(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            parent = rust_root / "features/alpha/mod.rs"
            win = rust_root / "features/alpha/win.rs"
            unix = rust_root / "features/alpha/unix.rs"
            beta = rust_root / "features/beta/mod.rs"
            for path in (parent, win, unix, beta):
                path.parent.mkdir(parents=True, exist_ok=True)
            parent.write_text(
                '#[cfg_attr(windows, path = r"win.rs")]\n'
                '#[cfg_attr(not(windows), path = "unix.rs")]\n'
                'mod child;\n',
                encoding="utf-8",
            )
            win.write_text("use super::super::beta as _;\n", encoding="utf-8")
            unix.write_text("use super::super::beta as _;\n", encoding="utf-8")
            beta.write_text("use super::alpha as _;\n", encoding="utf-8")
            rules, cycles = self.guard.scan_rust(root)
            self.assertFalse(rules["rust_module_path_ambiguous"])
            self.assertEqual([["alpha", "beta"]], cycles)
            self.assertEqual(2, rules["rust_cyclic_feature_dependencies"]["alpha->beta"])

            parent.write_text(
                '#[cfg_attr(windows, path = r"win.rs", path = "../../outside.rs")]\n'
                'mod child;\n',
                encoding="utf-8",
            )
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(
                1,
                rules["rust_module_path_ambiguous"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
            )

    def test_raw_path_root_alias_and_raw_include_suffix_are_resolved(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            lib = rust_root / "lib.rs"
            app = rust_root / "app/mod.rs"
            feature = rust_root / "features/alpha/mod.rs"
            tests = rust_root / "features/alpha_tests.rs"
            for path in (lib, app, feature, tests):
                path.parent.mkdir(parents=True, exist_ok=True)
            lib.write_text('#[path = r"app/mod.rs"] mod host;\n', encoding="utf-8")
            app.write_text("pub mod commands;\n", encoding="utf-8")
            feature.write_text(
                "fn run() { crate::host::commands::run(); }\n"
                "#[cfg(test)] mod tests {\n"
                '  include!(concat!(env!("CARGO_MANIFEST_DIR"), r#"/src/features/alpha_tests.rs"#));\n'
                "}\n",
                encoding="utf-8",
            )
            tests.write_text("use super::*;\n", encoding="utf-8")
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha->commands"])
            self.assertFalse(rules["rust_module_path_ambiguous"])
            self.assertFalse(rules["rust_crate_root_glob_imports"])

            feature.write_text('include!(r"../../../../outside.rs");\n', encoding="utf-8")
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(
                1,
                rules["rust_module_path_ambiguous"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
            )
            feature.write_text('include!(env!("DYNAMIC_RUST"));\n', encoding="utf-8")
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(
                1,
                rules["rust_module_path_ambiguous"][
                    "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                ],
            )

    def test_included_file_uses_declared_feature_owner_not_disk_parent(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            alpha = rust_root / "features/alpha/mod.rs"
            beta = rust_root / "features/beta/mod.rs"
            helper = rust_root / "features/beta/helper.rs"
            gamma = rust_root / "features/gamma/mod.rs"
            for path in (alpha, beta, helper, gamma):
                path.parent.mkdir(parents=True, exist_ok=True)
            alpha.write_text(
                'mod included { include!("../beta/helper.rs"); }\n',
                encoding="utf-8",
            )
            helper.write_text("use super::super::beta as _;\n", encoding="utf-8")
            beta.write_text("use crate::features::alpha as _;\n", encoding="utf-8")
            gamma.write_text("use crate::app::commands as _;\n", encoding="utf-8")
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual([["alpha", "beta"]], cycles)
            self.assertEqual(1, rules["rust_cyclic_feature_dependencies"]["alpha->beta"])
            self.assertEqual(1, rules["rust_cyclic_feature_dependencies"]["beta->alpha"])
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["gamma->commands"])
            self.assertNotIn("beta->beta", rules["rust_cyclic_feature_dependencies"])

    def test_crate_root_visible_use_aliases_are_scanned_across_files(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            lib = rust_root / "lib.rs"
            app = rust_root / "app/mod.rs"
            alpha = rust_root / "features/alpha/mod.rs"
            beta = rust_root / "features/beta/mod.rs"
            for path in (lib, app, alpha, beta):
                path.parent.mkdir(parents=True, exist_ok=True)
            app.write_text("pub mod commands;\n", encoding="utf-8")
            alpha.write_text(
                "fn run() { crate::host::commands::run(); crate::domains::beta::run(); }\n",
                encoding="utf-8",
            )
            beta.write_text("use crate::features::alpha as _;\n", encoding="utf-8")
            variants = (
                "pub use crate::{app as host, features as domains};\n",
                "pub(crate) use crate::{app as host, features as domains};\n",
                "pub(crate) use crate::app as host; pub(crate) use crate::features as domains;\n",
                "pub(super) use crate::{app as host, features as domains};\n",
                "pub(in crate) use crate::{app as host, features as domains};\n",
                '#[cfg(feature = "x")] pub(crate) use crate::{r#app as r#host, r#features as domains};\n',
            )
            for declaration in variants:
                with self.subTest(declaration=declaration):
                    lib.write_text("mod app; mod features;\n" + declaration, encoding="utf-8")
                    rules, cycles = self.guard.scan_rust(root)
                    self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha->commands"])
                    self.assertEqual([["alpha", "beta"]], cycles)
                    self.assertEqual(
                        1, rules["rust_cyclic_feature_dependencies"]["alpha->beta"]
                    )

    def test_private_root_uses_and_extern_self_alias_reach_descendants(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            lib = rust_root / "lib.rs"
            app = rust_root / "app/mod.rs"
            feature = rust_root / "features/alpha/mod.rs"
            for path in (lib, app, feature):
                path.parent.mkdir(parents=True, exist_ok=True)
            app.write_text("pub mod commands;\n", encoding="utf-8")
            feature.write_text("fn run() { crate::host::commands::run(); }\n", encoding="utf-8")
            variants = (
                "use app as host;\n",
                "pub(crate) use app as host;\n",
                "use {app as host};\n",
                "use {r#app as r#host};\n",
            )
            for declaration in variants:
                with self.subTest(declaration=declaration):
                    lib.write_text("mod app;\n" + declaration, encoding="utf-8")
                    rules, _ = self.guard.scan_rust(root)
                    self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha->commands"])
                    self.assertFalse(rules["rust_crate_root_alias_ambiguous"])

            lib.write_text("mod app; extern crate self as own;\n", encoding="utf-8")
            feature.write_text(
                "fn run() { crate::own::app::commands::run(); }\n",
                encoding="utf-8",
            )
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha->commands"])

    def test_root_alias_collector_ignores_uninvoked_macro_and_nested_uses(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            lib = rust_root / "lib.rs"
            app = rust_root / "app/mod.rs"
            feature = rust_root / "features/alpha/mod.rs"
            for path in (lib, app, feature):
                path.parent.mkdir(parents=True, exist_ok=True)
            lib.write_text(
                '#[path = "app/mod.rs"] mod host;\n'
                'macro_rules! shadow { () => { use crate::features::knowledge as host; }; }\n'
                'fn private_use() { use crate::features::knowledge as host; }\n'
                'mod nested { use crate::features::knowledge as host; }\n',
                encoding="utf-8",
            )
            app.write_text("pub mod commands;\n", encoding="utf-8")
            feature.write_text("fn run() { crate::host::commands::run(); }\n", encoding="utf-8")
            rules, cycles = self.guard.scan_rust(root)
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha->commands"])
            self.assertFalse(rules["rust_crate_root_alias_ambiguous"])
            self.assertFalse(cycles)

            lib.write_text(
                lib.read_text(encoding="utf-8") + "use host as forwarded;\n",
                encoding="utf-8",
            )
            feature.write_text(
                "fn run() { crate::forwarded::commands::run(); }\n",
                encoding="utf-8",
            )
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(1, rules["rust_feature_depends_on_app"]["alpha->commands"])

            lib.write_text(lib.read_text(encoding="utf-8") + "shadow!();\n", encoding="utf-8")
            rules, _ = self.guard.scan_rust(root)
            self.assertEqual(
                1,
                rules["rust_crate_root_alias_ambiguous"][
                    "pinvou3-app/src-tauri/src/lib.rs"
                ],
            )

    def test_root_macro_scan_ignores_attribute_payload_macros(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            lib = rust_root / "lib.rs"
            app = rust_root / "app/mod.rs"
            feature = rust_root / "features/alpha/mod.rs"
            for path in (lib, app, feature):
                path.parent.mkdir(parents=True, exist_ok=True)
            app.write_text("pub mod commands;\n", encoding="utf-8")
            feature.write_text("fn run() { crate::host::commands::run(); }\n", encoding="utf-8")
            lib.write_text(
                '#[path = "app/mod.rs"] mod host;\n'
                '#![doc = concat!("crate documentation ", env!("CARGO_PKG_NAME"))]\n'
                '#[cfg_attr(feature = "extra", doc = include_str!("../docs/extra.md"))]\n'
                'fn run() {}\n',
                encoding="utf-8",
            )
            rules, cycles = self.guard.scan_rust(root)
            self.assertFalse(
                rules["rust_crate_root_alias_ambiguous"],
                "macros inside attribute payloads are documentation, not root items",
            )
            self.assertFalse(cycles)

            # A real root invocation is still counted: the same file with an
            # actual item-position macro call reports the risk.
            lib.write_text(
                lib.read_text(encoding="utf-8") + "shadow!();\n",
                encoding="utf-8",
            )
            rules, _ = self.guard.scan_rust(root)
            self.assertTrue(
                rules["rust_crate_root_alias_ambiguous"],
                "an item-position macro invocation must stay flagged"
            )

    def test_rust_lexer_keeps_character_and_raw_literal_delimiters_out_of_items(self):
        tokens = self.guard.rust_syntax_tokens(
            "const OPEN: char = '{'; const CLOSE: u8 = b'}'; "
            "const ESC: char = '\\u{10_FFFF}'; const QUOTE: char = '\\''; "
            'const RAW: &str = r#"include!(\\"fake.rs\\") {"#; '
            'const BYTES: &[u8] = br#"}"#; include!("real.rs");'
        )
        self.assertNotIn("{", tokens)
        self.assertNotIn("}", tokens)
        self.assertEqual(1, tokens.count("include"))
        self.assertEqual(7, tokens.count("<literal>"))
        self.assertEqual(("'", "a"), self.guard.rust_syntax_tokens("'a"))

    def test_rust_scanner_rejects_external_group_kill_spawn(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            platform = rust_root / "platform/process.rs"
            platform.parent.mkdir(parents=True)
            platform.write_text(
                'fn run() {\n'
                '    Command::new("kill");\n'
                '    Command::new("/usr/bin/kill");\n'
                '    Path::new("kill");\n'
                '    connector_cli_command(cmd, "kill");\n'
                '    Command::new("taskkill");\n'
                '}\n',
                encoding="utf-8",
            )

            rules, _ = self.guard.scan_rust(root)

            # The generic `::new("kill")` pattern overlaps the Command/Path
            # specific ones, so those three shapes count twice each.
            self.assertEqual(
                7,
                rules["rust_external_group_kill_spawn"][
                    "pinvou3-app/src-tauri/src/platform/process.rs"
                ],
            )

    def test_rust_scanner_rejects_kill_in_stub_shaped_file(self):
        """unsupported.rs carries the live macOS kill_pid_tree (cfg(unix)),
        so the former allow-external-group-kill-stub file exception was
        removed; prove a stub-shaped file with the same cfg arms — an
        external kill next to a live unix arm — is now still flagged."""
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            rust_root = root / "pinvou3-app/src-tauri/src"
            stub = rust_root / "platform/os/unsupported.rs"
            stub.parent.mkdir(parents=True)
            stub.write_text(
                "/// macOS binds the cfg(unix) arm via glob re-export.\n"
                "pub fn kill_pid_tree(pid: u32) {\n"
                "    #[cfg(unix)]\n"
                "    { let _ = pid; }\n"
                "    #[cfg(not(unix))]\n"
                '    { Command::new("kill").args(["-9", "-42"]).output(); }\n'
                "}\n",
                encoding="utf-8",
            )

            rules, _ = self.guard.scan_rust(root)

            # The probe hits both the Command-specific and the generic
            # `::new("kill")` pattern, so it counts twice.
            self.assertEqual(
                2,
                rules["rust_external_group_kill_spawn"][
                    "pinvou3-app/src-tauri/src/platform/os/unsupported.rs"
                ],
            )

    def test_guard_does_not_track_file_line_counts(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            frontend = root / "pinvou3-app/src/features/sample/view.jsx"
            rust = root / "pinvou3-app/src-tauri/src/features/sample/mod.rs"
            frontend.parent.mkdir(parents=True)
            rust.parent.mkdir(parents=True)
            frontend.write_text("const value = 1;\n" * 2000, encoding="utf-8")
            rust.write_text("fn value() {}\n" * 2000, encoding="utf-8")

            frontend_rules = self.guard.scan_frontend(root)
            rust_rules, _ = self.guard.scan_rust(root)

            self.assertFalse(any("line" in rule for rule in frontend_rules))
            self.assertFalse(any("line" in rule for rule in rust_rules))

    def test_resource_scanner_rejects_platform_binaries_in_common(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            common = root / "pinvou3-app/src-tauri/resources/common/bundle/bin"
            common.mkdir(parents=True)
            (common / "tool.exe").write_bytes(b"MZ\x00\x00")
            (common / "tool").write_bytes(b"\x7fELF")
            generated = (
                root
                / "pinvou3-app/src-tauri/resources/common/generated/node_modules/tool"
            )
            generated.parent.mkdir(parents=True)
            generated.write_bytes(b"\x7fELF")
            platform = root / "pinvou3-app/src-tauri/resources/platforms/linux/x86_64"
            platform.mkdir(parents=True)
            (platform / "allowed").write_bytes(b"\x7fELF")

            rules = self.guard.scan_resources(root)

            self.assertEqual(2, sum(rules["common_platform_binaries"].values()))


class ArchitectureGuardRepositoryTests(unittest.TestCase):
    def test_checked_in_baseline_passes(self):
        result = subprocess.run(
            [sys.executable, str(SCRIPT_PATH)],
            cwd=REPO_ROOT,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            check=False,
        )
        self.assertEqual(0, result.returncode, result.stdout)
        self.assertIn("architecture guard passed", result.stdout)

    def test_checked_in_baseline_passes_the_target_branch_ratchet(self):
        # CI runs the guard with --base-ref; exercise the same path here so a
        # baseline that only legalizes debt the target branch does not carry
        # (or that this scanner can no longer see) fails in the suite, not in
        # CI. Requires origin/main, matching the workflow checkout.
        probe = subprocess.run(
            ["git", "rev-parse", "--verify", "origin/main^{commit}"],
            cwd=REPO_ROOT,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if probe.returncode:
            self.skipTest("origin/main is unavailable")
        result = subprocess.run(
            [sys.executable, str(SCRIPT_PATH), "--base-ref", "origin/main"],
            cwd=REPO_ROOT,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            check=False,
        )
        self.assertEqual(0, result.returncode, result.stdout)
        self.assertIn("architecture guard passed", result.stdout)

    def test_baseline_is_valid_json_with_expected_schema(self):
        baseline = json.loads(
            (REPO_ROOT / "scripts/architecture-baseline.json").read_text(encoding="utf-8")
        )
        self.assertEqual(1, baseline["schema_version"])
        self.assertIn("rules", baseline)
        self.assertIn("rust_feature_cycles", baseline)

    def test_detection_rule_census_locks_scanner_and_baseline(self):
        guard = load_guard_module()
        expected = set(CENSUS_DETECTION_RULES) - set(guard.RETIRED_DETECTION_RULES)
        with tempfile.TemporaryDirectory() as directory:
            empty = Path(directory)
            census = {
                **guard.scan_frontend(empty),
                **guard.scan_rust(empty)[0],
                **guard.scan_resources(empty),
            }
        self.assertEqual(
            expected, set(census), "scanner rule registry drifted from the census"
        )
        baseline = json.loads(
            (REPO_ROOT / "scripts/architecture-baseline.json").read_text(encoding="utf-8")
        )
        self.assertEqual(
            expected,
            set(baseline["rules"]) - set(guard.RETIRED_DETECTION_RULES),
            "baseline rule keys drifted from the census",
        )

    def test_checked_in_retirement_ledger_is_valid(self):
        # The ledger seed ships so the documented registration path exists;
        # keep it pinned to the loader's schema (the doc instructs registering
        # retirements in this exact file).
        guard = load_guard_module()
        ledger = guard.load_retirement_ledger(REPO_ROOT)
        self.assertEqual({"schema_version": 1, "retirements": []}, ledger)


class ArchitectureGuardAliasScopeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.guard = load_guard_module()

    def test_root_alias_lexical_scopes_preserve_dependency_ratchet(self):
        samples = (
            ("use crate as root; fn run(){root::app::commands::x();} "
             "mod tests {use crate::platform as root;}", True),
            ("use crate as root; fn run(){use crate::platform as root; root::os::x();} "
             "fn sibling(){root::app::commands::x();}", True),
            ("use crate as root; mod child {fn run(){root::app::commands::x();}}", False),
            ("use crate as root; mod child {fn run(){super::root::app::commands::x();}}", True),
            ("fn run(){root::app::commands::x(); use crate as root;}", True),
            ("mod first {use crate as root; fn run(){root::app::commands::x();}} "
             "mod second {use crate::platform as root; fn run(){root::os::x();}}", True),
            ("use crate as root; fn outer(){ {use crate::platform as root; root::os::x();} "
             "root::app::commands::x();}", True),
        )
        for source, expects_app in samples:
            with self.subTest(source=source), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                target = root / "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                target.parent.mkdir(parents=True)
                target.write_text(source, encoding="utf-8")
                rules, cycles = self.guard.scan_rust(root)
                count = rules["rust_feature_depends_on_app"]["alpha->commands"]
                self.assertEqual(expects_app, bool(count))
                self.assertFalse(rules["rust_crate_root_alias_ambiguous"])
                baseline = {"schema_version": 1, "rules": {name: {} for name in rules},
                            "rust_feature_cycles": []}
                current = {"schema_version": 1,
                           "rules": {name: dict(value) for name, value in rules.items()},
                           "rust_feature_cycles": cycles}
                failures, _ = self.guard.compare(current, baseline)
                if expects_app:
                    self.assertTrue(any("rust_feature_depends_on_app" in item for item in failures))
                else:
                    self.assertFalse(any("rust_feature_depends_on_app" in item for item in failures))

    def test_extern_self_prelude_is_distinct_from_ordinary_root_use(self):
        samples = (
            ("fn run(){own::app::commands::x();}", True),
            ("use own::{app as host}; fn run(){host::commands::x();}", True),
            ("use own::{self, app as host}; fn run(){host::commands::x();}", True),
            ("use own; fn run(){own::app::commands::x();}", True),
            ("use crate::platform as own; fn run(){own::os::x();}", False),
            ("fn run(){use crate::platform as own; own::os::x();} "
             "fn sibling(){own::app::commands::x();}", True),
            ("fn run(){ordinary::app::commands::x();}", False),
        )
        for source, expects_app in samples:
            with self.subTest(source=source), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                rust = root / "pinvou3-app/src-tauri/src"
                target = rust / "features/alpha/mod.rs"
                target.parent.mkdir(parents=True)
                (rust / "lib.rs").write_text(
                    "extern crate self as own; use crate as ordinary; mod features; mod app;\n",
                    encoding="utf-8",
                )
                target.write_text(source, encoding="utf-8")
                rules, cycles = self.guard.scan_rust(root)
                self.assertEqual(expects_app, bool(rules["rust_feature_depends_on_app"]))
                self.assertFalse(rules["rust_crate_root_alias_ambiguous"])
                baseline = {"schema_version": 1, "rules": {name: {} for name in rules},
                            "rust_feature_cycles": []}
                current = {"schema_version": 1,
                           "rules": {name: dict(value) for name, value in rules.items()},
                           "rust_feature_cycles": cycles}
                failures, _ = self.guard.compare(current, baseline)
                self.assertEqual(expects_app, any("rust_feature_depends_on_app" in item for item in failures))

    def test_root_alias_conflicts_and_cycles_fail_closed(self):
        for source in (
            "use crate as root; use crate::platform as root; fn f(){root::app::commands::x();}",
            "use b as a; use a as b; fn f(){a::app::commands::x();}",
        ):
            with self.subTest(source=source), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                target = root / "pinvou3-app/src-tauri/src/features/alpha/mod.rs"
                target.parent.mkdir(parents=True)
                target.write_text(source, encoding="utf-8")
                rules, cycles = self.guard.scan_rust(root)
                self.assertTrue(rules["rust_crate_root_alias_ambiguous"])
                baseline = {"schema_version": 1, "rules": {name: {} for name in rules},
                            "rust_feature_cycles": []}
                current = {"schema_version": 1,
                           "rules": {name: dict(value) for name, value in rules.items()},
                           "rust_feature_cycles": cycles}
                failures, _ = self.guard.compare(current, baseline)
                self.assertTrue(any("rust_crate_root_alias_ambiguous" in item for item in failures))


if __name__ == "__main__":
    unittest.main()
