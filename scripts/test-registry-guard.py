#!/usr/bin/env python3
"""Test-registry guard: fail on duplicate test registrations or missing pins.

A duplicated `#[test]` attribute registers one function twice while silently
stripping the attribute from its neighbor — both halves happened in PR #455
(round 26 and again in round 28), and raw run totals cannot catch the pair
because the inflation and the deflation cancel. Against
`cargo test --lib -- --list` this guard asserts:

  1. every test path is registered at most once (duplicate = inflated run);
  2. every consent-critical pin in REQUIRED_PINS is present exactly once
     (absent = a stolen attribute silenced the pin). Pins are FULL libtest
     paths: matching only the function's last segment would let a same-named
     test planted in a different module satisfy a pin whose real test lost
     its attribute there (the substitution hole). The cost is that moving a
     pinned test to another module turns the guard red — loud and
     one-line-to-fix, which is the direction a pin should fail. Extend
     REQUIRED_PINS when a new consent/rollback-critical pin lands.

Platform caveat (review #455 round-30 m10, re-derived r2 review; count
corrected round-3 review, re-census round-7 review): three REQUIRED_PINs are
`#[cfg(unix)]`-gated (each needs an unreadable-file or mode-dependent
fixture: sessions/import.rs, features/marketplace/mod.rs, and the
recycle-bin secrets-restore pin), and three more are
`#[cfg(target_os = "linux")]`-gated (the two non-UTF-8 spool
pins — premises are APFS-EILSEQ-impossible on macOS — and the
virtual-display pin behind its module's linux gate), so a local run misses
pins on
any non-Linux host — `cfg(unix)` holds on macOS for the first pair, the Linux
pair needs Linux; the CI rust-test leg that wires this guard is Linux, where
every configuration resolves. The registry scope is the pinvou3-app/src-tauri
crate; covering the other test manifests (e.g. pinvou-cli) is a registered
follow-up.

Static-scan boundary (review #1518 round-11, narrowed round-12): a pin's
ignore status is read from lexically-written attributes in lib-graph source
files. An `#[ignore]` arriving through code generation — `macro_rules!`,
`include!`, a proc-macro — is invisible to the source side, and so is a
pin moved outside the graph (integration `tests/`, bin targets). The
list-presence half still demands the registered path, so relocation
fails loud; but a *generated* `#[ignore]` on a pin that stays listed
would stay green — relocating a pin into generated code is tampering,
not an edit. The scanner follows `#[path]` wiring both at file top level
and inside inline modules (round-12: resolved per the rustc rule — the
declaring file's directory at top level, the externals' child directory
plus the inline-module components inside one), so both legal wirings are
scanned, and `main` fails CLOSED on a registered pin whose source it
cannot attribute (unmodelled wiring, macro-generated test, or
raw-identifier `mod r#type;`) instead of trusting the registry entry.
An `#[ignore]` attribute head written mid-line — behind the inline-module
opener (`rustfmt::skip` hand-packing) or behind any code on its line —
is refused outright (round-22 review): the run scanner only starts runs
at line starts, so the entry would be invisible while the fn's own
next-line `#[test]` keeps it attributable — the exact false-green shape
the fail-closed net cannot see (the net only fires when NOTHING
attributes to the fn). Round-23 closed the matching ENTRY holes on the
wiring side: a mid-line `#[cfg_attr(pred, path = "...")]` head is refused
like the direct form (the run-level cfg_attr refusal never ran for a
non-run-start line), a `#` / `[` attribute head split across lines is
re-joined before lexing so path wiring and `#[ignore]` written that way
enter the scan, and a plain inline opener sharing a run's closing line
(`#[cfg(windows)] mod outer {`) is recorded so a cfg-mutex `#[path]` twin
cannot silently redirect its children.

Round-20 review (head 8b7945154c) closed the packed-layout half of that
promise: a `#[path]` entry whose line also carries the `mod` declaration
(rustfmt::skip hand-packing), a path value wrapped in `#[cfg_attr(...)]`
(the predicate cannot be decided statically and the plain-resolution spot
would silently stand in for the wired source), a `#[path = "..."]`
attribute head appearing mid-line after code, and a `mod` declaration
split across lines behind a pending wiring are all refused outright —
each previously let a same-named conventional file fabricate the pin's
attribution. Forms that need no refusal are now modelled instead:
`#` and `[` separated by spaces (`# [path = "x.rs"]`) and a leading UTF-8
BOM (rustc accepts both; the old head regex/line-start probe silently
dropped the wiring).

Run it from anywhere (paths are anchored to this script's repo location);
it reuses cargo's artifacts, and CI wires it into the linux rust-test leg
right after `cargo test --lib --no-run`.
"""

import collections
import os
import re
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MANIFEST = os.path.join(REPO_ROOT, "pinvou3-app", "src-tauri", "Cargo.toml")

# Consent/rollback-critical regression pins, as FULL libtest paths (what
# `cargo test --lib -- --list` prints). A missing entry here means the pin's
# `#[test]` attribute was lost to an edit — the exact failure this guard
# exists for (PR #455 rounds 26 and 28). Full paths close the substitution
# hole: a same-named test in another module cannot satisfy a pin. Moving a
# pinned test to another module fails loud with the new location; update the
# path in that (rare, deliberate) case.
REQUIRED_PINS = [
    # features/sessions (PR #835 r8/r9 waves): rollback-critical fork/import
    # pins — a stolen `#[test]` here would let the fork binding replication,
    # the bind-failure rollback arm (source needle; no deterministic
    # filesystem fault injection exists between persist and bind), the
    # three-state skip probe, or the counter-arm total forwarding regress
    # silently (each is a silent-data-shape failure class, the guard's charter).
    # 回流社区 #836：来源按末段匹配登记裸名；本仓守卫已演进为全路径相等，
    # 按本仓契约改写为 registry 全路径。
    "features::sessions::fork::tests::fork_rebinds_workspace_binding_for_branch",
    "features::sessions::fork::tests::fork_bind_failure_rollback_arm_is_pinned",
    "features::sessions::import::tests::import_reports_stat_fault_instead_of_overwriting_existing_record",
    "features::assistant::engine::forwarder::transcript_commit_tests::all_transcript_commit_arms_forward_the_computed_total",
    # commands/tests.rs: the install-path consent rollback pair (round-33
    # minor 6, review #455) — exactly the consent/rollback class this guard
    # exists to protect from attribute theft.
    "app::commands::tests::install_validation_failure_rollback_leaves_no_consent_rows",
    "app::commands::tests::install_consent_sync_persist_failure_is_honest_and_keeps_pack",
    # scope.rs: exact-cleanup hijack pin (round-26 MAJOR 1) and the
    # state_changed hot-refresh gate pin (round-28 MINOR 3) — the pair whose
    # attributes were swapped by the round-28 insertion.
    "features::marketplace::scope::tests::exact_cleanup_never_reowns_absent_dir_id_onto_foreign_claim",
    "features::marketplace::scope::tests::enable_packages_state_changed_tracks_persisted_delta",
    # marketplace/mod.rs: secrets resync keeps the previous registry on
    # unreadable state, and (round-30 MAJOR) a faulting mid-rebuild keyring
    # read discards the partial rebuild wholesale instead of leaving a
    # half-rebuilt registry.
    "features::marketplace::tests::secret_values_resync_unreadable_registry_keeps_previous",
    "features::marketplace::tests::secret_values_resync_keyring_fault_keeps_previous_registry",
    # plugin_import.rs: rebaseline keeps the restore point through a supply
    # failure rollback.
    "features::marketplace::plugin_import::tests::unified_import_keeps_backup_through_supply_failure_rollback",
    # recycle_bin.rs: consent-gate collision pin, secrets-restore pin, and
    # the supply-failure rollback pin.
    "features::marketplace::recycle_bin::tests::restore_consent_gate_never_reowns_collided_pack_id",
    "features::marketplace::recycle_bin::tests::restore_secrets_pack_into_uninitialized_scope_persists_consent",
    "features::marketplace::recycle_bin::tests::restore_mcp_supply_failure_rolls_back_to_recycle_bin",
    # marketplace/mod.rs (round-34): a legacy scope file that exists but
    # cannot be consumed must fail closed over the DenyAll fallback, never
    # migrate as "nothing was disabled" while the wide signal initializes
    # plain fully-on.
    "features::marketplace::tests::corrupt_legacy_file_fails_closed_not_implicitly_all_on",
    "features::marketplace::tests::schema_invalid_legacy_file_fails_closed",
    # feat/connector-connect-grants-enable (community PR pinvou-agent#741
    # backflow), scope.rs consent pins: the boot verdict guard and its legacy
    # cohort, the recovery hold (set + revoke re-arm), the in-lock ledger
    # recheck, the global-grant toggle-off asymmetry, and the enable-reporting
    # grant awareness.
    "features::marketplace::scope::tests::connect_refresh_never_overrides_a_stored_verdict",
    "features::marketplace::scope::tests::legacy_migrated_disable_survives_the_boot_refresh",
    "features::marketplace::scope::tests::recovery_hold_keeps_the_boot_backfill_fail_closed",
    "features::marketplace::scope::tests::revoke_rearms_a_recovery_hold_its_grant_cleared",
    "features::marketplace::scope::tests::gesture_grant_rechecks_the_ledger_under_the_lock",
    "features::marketplace::scope::tests::toggle_off_in_one_scope_removes_the_global_grant",
    "features::marketplace::scope::tests::known_bundle_shortcut_captures_the_standing_reliance_token",
    "features::marketplace::scope::tests::teardown_regrant_between_gate_and_tail_declines_an_empty_capture_completion",
    "features::marketplace::scope::tests::completion_over_committed_tokenless_consent_validates_the_final_state",
    "features::marketplace::scope::tests::fresh_completion_finalizes_its_own_grant",
    "features::marketplace::scope::tests::completed_owner_supersedes_a_late_relied_completion",
    "features::marketplace::scope::tests::gateless_refresh_tail_validates_the_standing_consent_it_observed",
    "features::marketplace::scope::tests::welcome_enable_commits_the_pending_connect_grant_it_acknowledges",
    "features::marketplace::scope::tests::connect_grant_enables_uninitialized_scope_and_user_off_stays_off",
    "features::marketplace::scope::tests::enable_reporting_treats_a_connect_granted_id_as_applied",
    # Connect-consent contract family (footprint restore, consumed grant,
    # marker attribution, token ownership, replacement-pending and
    # lost-reliance commit declines): in this repo the whole family lives at
    # features/connectors/skill_gate.rs (`mod tests`), including the
    # compensating-revoke / relied-grant commit contract — there is no
    # app/connector_consent_tests.rs here.
    "features::connectors::skill_gate::tests::skill_gate_consent_failure_message_keeps_the_frontend_marker",
    "features::connectors::skill_gate::tests::boot_refresh_never_reverts_a_verdict_after_a_failed_connect",
    "features::connectors::skill_gate::tests::revoke_restores_exactly_the_scopes_the_grant_lifted",
    "features::connectors::skill_gate::tests::revoke_restores_the_lifted_rows_in_initialized_scopes",
    "features::connectors::skill_gate::tests::revoke_restores_a_scope_that_materializes_mid_connect",
    "features::connectors::skill_gate::tests::revoke_leaves_a_consumed_grant_alone",
    "features::connectors::skill_gate::tests::revoke_restores_markers_only_where_the_lift_found_one",
    "features::connectors::skill_gate::tests::stale_revoke_leaves_a_replacement_grant_alone",
    "features::connectors::skill_gate::tests::committed_relied_grant_survives_the_in_flight_revoke",
    "features::connectors::skill_gate::tests::stale_commit_leaves_a_replacement_owner_alone",
    "features::connectors::skill_gate::tests::revoked_relied_grant_reports_lost_and_commits_nothing",
    # The M4 compensation at the shared trait-helper level: a fresh gate grant
    # whose materialization fails must be revoked (fail-closed failure card).
    "features::connectors::skill_gate::tests::failed_materialization_revokes_a_fresh_connect_grant",
    # The absorbed skill_gate-layer relied-grant commit contract family (the
    # open monolith pins these too): every connect/refresh body must commit
    # or decline exactly like the scope-layer grant_revoke_commit tests above.
    "features::connectors::skill_gate::tests::failed_materialization_leaves_a_standing_consent_alone",
    "features::connectors::skill_gate::tests::connect_body_commits_the_relied_standing_grant",
    "features::connectors::skill_gate::tests::connect_body_fails_when_the_relied_grant_vanishes_before_its_commit",
    "features::connectors::skill_gate::tests::refresh_body_fails_when_the_relied_grant_vanishes_before_its_commit",
    "features::connectors::skill_gate::tests::connect_body_fails_when_the_relied_grant_commit_cannot_persist",
    # connector_cli.rs: the aggregate runs every gate and reports the first
    # error only after all finished — the caller's wrap-up-on-error contract.
    "features::connectors::connector_cli::tests::aggregate_keeps_successful_sibling_mutations_while_reporting_failure",
    # 回流 community PR pinvou-agent#826（computer-use 虚拟显示，R16 登记）：
    # 该 consent/redaction 关键面的 pin——gate 的 no-boot 预检（拒绝的调用
    # 不得启动栈或注册 session）、audit 脱敏信任边界（模型自由文本不得进入
    # audit 日志）、pid-0 receipt 语义、display-target 行生命周期
    # （stop/revoke/stop-latch 重断言 + 受守卫的 registry 写入）、late-delta
    # 诚实通道，以及 kill-identity gate 主体（安全 kill 依据记录的身份而非
    # pid 数字决策）。来源为裸测试名，此处按本仓约定改写为 FULL libtest
    # 路径；kill pin 位于 #[cfg(target_os = "linux")] 门控的
    # linux_virtual.rs，在接线本守卫的 Linux CI 上解析。
    "features::computer_use::tool::tests::gate_refused_input_does_not_boot_the_backend",
    "features::computer_use::tool::tests::open_audit_target_withholds_the_model_free_text",
    "features::computer_use::tool::tests::open_receipt_states_pid_zero_semantics",
    "features::computer_use::tool::tests::admitted_run_reasserts_the_display_target_row_after_a_stop",
    "features::computer_use::tool::tests::revoked_session_keeps_no_display_target_row",
    "features::computer_use::guard::tests::revoke_session_clears_the_display_target_row",
    "features::computer_use::guard::tests::stop_all_clears_display_target_rows",
    "features::computer_use::guard::tests::set_session_target_if_live_refuses_stopped_and_disabled",
    "features::computer_use::tool::tests::reassert_skips_the_row_when_a_stop_has_landed",
    "features::computer_use::tool::tests::late_target_note_append_surfaces_as_delta",
    "features::computer_use::tool::tests::target_note_shrink_and_regrowth_resurface_as_deltas",
    "features::computer_use::platform::virtual_display::linux_virtual::tests::kill_verified_children_decides_on_recorded_identity",
    # Scheduled spool non-UTF-8 filename regressions: the fixture
    # premise is only constructible on Linux (APFS rejects such names at the
    # syscall layer with EILSEQ; #819), so both regressions are
    # #[cfg(target_os = "linux")] and their macOS coverage is delegated to
    # the Linux rust-test leg. Pin them by full libtest path so a rename or
    # an accidental re-gating cannot silently drop that Linux coverage.
    "features::scheduled::tasks::creation_requests::tests::non_utf8_squatters_do_not_starve_legitimate_records",
    "features::scheduled::tasks::creation_requests::tests::non_utf8_spool_names_are_quarantined",
    # PR #809 tri-mode (round-24 review R-9): the six consent-critical pins
    # the mutation round proved load-bearing — the approval-surface decision
    # truth table (force-card-beats-grant ladder), the cross-session
    # grant/denial cache scoping (a session's grant must never serve
    # another), the unattended engine lane's ruleset Full forcing (a stored
    # Yolo scheduled run must never compose Floor or prompt), the Auto
    # downgrade companion-flag recovery (an old binary rewriting the mode
    # map must not lose explicit Auto), the claim-before-mint trio's claim
    # half (a bogus plan id must not mint a phantom mode entry), and the two
    # posture-mapping tables (static policy + the per-turn ChangeMode op
    # arm: Yolo is (true, Bypass), Auto stays (false, Suggest)).
    "features::assistant::pending_approvals::tests::forkguard_approval_surface_decision_truth_table",
    "features::assistant::pending_approvals::tests::forkguard_approval_surface_grant_and_denial_scoping",
    "features::assistant::safety_deny_rules::tests::forkguard_ruleset_profile_engine_lane_forces_full_for_unattended_runs",
    "features::sessions::tests::session_auto_mode_is_downgrade_parseable_via_companion_flag",
    "features::sessions::tests::claim_on_unknown_id_bails_before_minting_an_entry",
    "features::assistant::session_policy::tests::approval_params_follow_the_tri_mode_safety_postures",
    "features::assistant::engine_pool::tests::safety_change_mode_op_arms_mirror_the_send_op_table",
]
