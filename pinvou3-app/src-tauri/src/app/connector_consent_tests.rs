//! Real connector / marketplace / credential composition regressions.
//! The app owns integration; feature-local unit tests stay with their owner.

mod consent_sync_tests {
    use crate::features::marketplace::{ConnectorScope, load_disabled_bundles_for};
    use crate::platform::test_support::with_temp_home;

    /// Seed the post-migration plain-scope shape ("plain" initialized, nothing
    /// stored) — the load-bearing precondition the ledger tests share verbatim.
    fn seed_initialized_plain_scope() {
        let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"scopes":{},"initialized":["plain"],"plain_defaults_migrated":true}"#,
        )
        .unwrap();
    }

    /// Round-31 BLOCKER negative control (review #455), flipped to the grant
    /// direction (feat/connector-connect-grants-enable), consent-leg form: an
    /// initialized scope, a connected connector the user explicitly turned OFF
    /// after its connect grant, then the boot refresh's consent leg — the
    /// stored row must survive. This is the test that fails on the round-30
    /// form (a plain membership push re-added the row at every boot); under
    /// the grant it is the re-GRANT that must stay ledger-gated: a refresh
    /// re-granting would REMOVE the user's row. Also pins the reconnect
    /// direction — teardown (exact removal) clears the ledger entry AND the
    /// grant, so a fresh install / reconnect re-grants.
    /// (517/Community suite port: the consent leg drives
    /// `grant_connect_enable_refresh` — the Official trait design's boot
    /// consent leg, where the verdict guard lives.)
    #[test]
    fn refresh_consent_leg_does_not_revert_user_off_but_reconnect_regrants() {
        use crate::features::marketplace::scope::{
            grant_connect_enable, remove_bundle_from_disabled_scopes_exact,
        };

        with_temp_home("pinvou3-skillgate-consent-sync", || {
            // Initialize plain via the raw store shape (the migration's own
            // verdict write; the composer's first write seeds the same).
            seed_initialized_plain_scope();

            // First connect: the grant lands — the connector is ENABLED (no
            // stored row) and the pair is ledgered.
            grant_connect_enable("connector-x").unwrap();
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"connector-x".to_string()),
                "the connect grant must leave the connector enabled"
            );

            // The user turns the connector off: the composer whole-list write
            // adds the row and removes the grant, while the ledger entry
            // survives.
            crate::features::marketplace::save_disabled_bundles_for(
                ConnectorScope::Plain,
                &["connector-x".to_string()],
            )
            .unwrap();
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"connector-x".to_string()),
                "fixture: the user off added the row"
            );

            // The startup refresh's consent leg runs for the connected
            // connector: the LEDGER must keep it from re-granting — a
            // re-grant would delete the user's row (the round-30/31 family
            // failure in the grant direction).
            crate::features::marketplace::grant_connect_enable_refresh("connector-x").unwrap();
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"connector-x".to_string()),
                "the startup refresh must NOT revert an explicit user off (a ledger-gate loss re-grants here)"
            );

            // Reconnect direction: teardown (exact removal) clears the
            // ledger entry and the grant, so the next consent write re-grants
            // the connector enabled.
            remove_bundle_from_disabled_scopes_exact("connector-x").unwrap();
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"connector-x".to_string()),
                "fixture: the teardown cleared the stored row"
            );
            grant_connect_enable("connector-x").unwrap();
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"connector-x".to_string()),
                "a fresh install / reconnect must re-grant the connector enabled after teardown"
            );
        });
    }
}

/// The compensating-revoke / relied-grant-commit contract pins
/// (feat/connector-connect-grants-enable, community rounds 1-12). On the
/// community tree these live against the monolithic `apply_skills_command`
/// body; the Official trait design splits that body, and every invariant here
/// is expressed at the scope layer it actually protects — the gate outcome
/// comes from the real gated entries (`deny_first_register_connector` /
/// `deny_first_register_connector_refresh`), and the compensating revoke /
/// commit run through the same crate-internal surface the production bodies
/// drive.
mod grant_revoke_commit_tests {
    // Registration note: `features/connectors/skill_gate.rs` owns the pinned
    // canonical names of this contract (the test-registry guard requires each
    // consent-critical pin exactly once). This module keeps its composed-surface
    // twins under `_app_composition` names so both registries stay distinct;
    // no coverage differs between the two sets.
    use crate::features::marketplace::{
        ConnectorScope, deny_first_register_connector, deny_first_register_connector_refresh,
        load_disabled_bundles_for, revoke_connect_enable, save_disabled_bundles_for,
    };
    use crate::platform::test_support::with_temp_home;

    fn store_json() -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(
                crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
            )
            .unwrap(),
        )
        .unwrap()
    }

    /// Round-2 review: the exact-footprint restore has no pin of its own —
    /// the sibling pins lift rows in EVERY initialized scope, where the
    /// footprinted and the unconditional restore are indistinguishable. This
    /// pin builds the discriminating shape: plain initialized holding the
    /// default-off row (the grant lifts it), code initialized EMPTY (the
    /// grant lifts nothing there) — the compensation must rebuild plain's row
    /// and NOT downgrade code's enabled-by-absence to a liftable default-off
    /// row. Reverting the revoke to the unconditional per-mode restore fails
    /// the code-scope legs. Round-3 review: the fixture row is an UNMARKED
    /// no-ledger verdict, so the restore must also keep its attribution —
    /// re-adding a registration marker the pre-grant state did not have
    /// would downgrade the explicit verdict to a liftable install default.
    #[test]
    fn revoke_restores_exactly_the_scopes_the_grant_lifted_app_composition() {
        with_temp_home("pinvou3-skillgate-revoke-footprint", || {
            let store = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::write(
                &store,
                r#"{"scopes":{"plain":["feishu"]},"initialized":["plain","code"],"plain_defaults_migrated":true}"#,
            )
            .unwrap();
            // Fixture check: code's stored list is empty, so feishu is
            // enabled-by-absence there before the connect.
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Code).contains(&"feishu".to_string()),
                "fixture: code must compute feishu ON by row absence"
            );

            // The gesture grant (what the connect body's gate writes) lifts
            // plain's row; the "materialization failure" is this test driving
            // the compensating revoke directly, exactly what the M4 hook runs.
            let grant = deny_first_register_connector("feishu", true).unwrap();
            assert!(
                grant.granted && grant.lifted_scopes.iter().any(|k| k == "plain"),
                "fixture: the gesture grants and lifts plain's row: {grant:?}"
            );
            revoke_connect_enable(&grant).unwrap();
            let raw = store_json();
            assert_eq!(
                raw["scopes"]["plain"],
                serde_json::json!(["feishu"]),
                "the lifted row must be restored in the scope the grant lifted: {raw}"
            );
            assert!(
                raw["default_off_scopes"].get("plain").is_none_or(|ids| !ids
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu"))),
                "the restored row must keep its pre-grant attribution — the fixture row is an \
                 UNMARKED no-ledger verdict, and re-adding a registration marker would \
                 downgrade it to a liftable install default (round-3 review): {raw}"
            );
            // THE footprint legs: the grant lifted nothing in code, so the
            // compensation must leave code's stored shape alone — no row, no
            // marker, feishu still computed-ON there.
            assert!(
                !raw["scopes"].get("code").is_some_and(|ids| ids
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu"))),
                "the compensation must not downgrade code's explicit on: {raw}"
            );
            assert!(
                !raw["default_off_scopes"].get("code").is_some_and(|ids| ids
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu"))),
                "the compensation must not marker code's enabled-by-absence: {raw}"
            );
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Code).contains(&"feishu".to_string()),
                "code must stay computed-ON after the compensation"
            );
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu"))
                    && !raw["install_default_synced"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the revoke must still strip the grant and the ledger: {raw}"
            );

            // The restored plain row is verdict-shaped: the boot refresh must
            // not complete the enable over it.
            crate::features::marketplace::grant_connect_enable_refresh("feishu").unwrap();
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain).contains(&"feishu".to_string()),
                "the boot refresh must not complete the enable over the restored verdict"
            );
        });
    }

    /// Round-2 review M1: the gesture grant lifts stored rows in EVERY
    /// initialized DenyAll scope, and an initialized scope's stored list is
    /// its sole truth — so a connect whose materialization then failed used
    /// to leave the connector computed-ON by row-absence behind the failure
    /// card, with the next boot refresh silently completing the enable. The
    /// revoke must REBUILD the lifted rows — row back in every initialized
    /// DenyAll scope, so the failure end-state is fail-closed on both scope
    /// kinds and the restored row re-arms the verdict guard against the boot
    /// backfill. Round-3 review: the restoration is attribution-faithful — an
    /// UNMARKED verdict row must come back UNMARKED.
    #[test]
    fn revoke_restores_the_lifted_rows_in_initialized_scopes() {
        with_temp_home("pinvou3-skillgate-revoke-restore", || {
            // Initialized plain scope holding an off-row, no ledger, no
            // grant: the no-ledger verdict cohorts (a legacy-migrated
            // disable, or a toggle-off after a failed connect persist — the
            // exact state the failure card's "reconnect to retry" steers
            // into).
            let store = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::write(
                &store,
                r#"{"scopes":{"plain":["feishu"]},"initialized":["plain"],"plain_defaults_migrated":true}"#,
            )
            .unwrap();

            let grant = deny_first_register_connector("feishu", true).unwrap();
            assert!(
                grant.granted && grant.lifted_scopes.iter().any(|k| k == "plain"),
                "fixture: the gesture lifts the stale row: {grant:?}"
            );
            revoke_connect_enable(&grant).unwrap();
            let raw = store_json();
            assert_eq!(
                raw["scopes"]["plain"],
                serde_json::json!(["feishu"]),
                "the revoke must restore the lifted row in the initialized scope: {raw}"
            );
            assert!(
                raw["default_off_scopes"].get("plain").is_none_or(|ids| !ids
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu"))),
                "the revoke must restore the verdict's own attribution — the fixture row is \
                 UNMARKED, and re-adding a registration marker would downgrade it to a \
                 liftable install default (round-3 review): {raw}"
            );
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu"))
                    && !raw["install_default_synced"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the revoke must still remove the grant and the ledger: {raw}"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain).contains(&"feishu".to_string()),
                "the initialized scope must compute OFF again after the revoke"
            );

            // The restored row is verdict-shaped: the boot refresh must not
            // complete the enable the failed connect started.
            crate::features::marketplace::grant_connect_enable_refresh("feishu").unwrap();
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain).contains(&"feishu".to_string()),
                "the boot refresh must not complete the enable over the restored verdict"
            );
            let raw = store_json();
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu")),
                "the boot refresh must not grant over the restored verdict: {raw}"
            );
        });
    }

    /// Round-3 review MAJOR: the fresh-home grant covers the UNINITIALIZED
    /// DenyAll scopes through the grant alone — `lifted_scopes` stays empty,
    /// so the lifted-row restores cannot see them. If such a scope
    /// MATERIALIZES between the grant and the compensating revoke (the
    /// composer's whole-list write or another pack's enable initializing it
    /// from a post-grant snapshot names other packs and keeps the grant), its
    /// stored list computes the connector ON by row-absence once the grant is
    /// gone: fail-open behind the failure card, and the next boot refresh
    /// completes the enable (no row anywhere for the verdict guard, no ledger
    /// for the gate). The revoke must rebuild the deny-first shape (row +
    /// marker — what a deny-first registration would have written) in the
    /// covered scopes that have since materialized.
    #[test]
    fn revoke_restores_a_scope_that_materializes_mid_connect_app_composition() {
        with_temp_home("pinvou3-skillgate-revoke-covered", || {
            // Fresh home: NEITHER DenyAll scope is initialized, so the grant
            // lands in the uninitialized arms — grant + ledger pairs, no
            // rows, both scopes covered on the outcome.
            let grant = deny_first_register_connector("feishu", true).unwrap();
            assert!(grant.granted, "fixture: the fresh-home grant must land");
            assert!(
                grant.lifted_scopes.is_empty(),
                "fixture: an uninitialized scope lifts nothing: {grant:?}"
            );
            assert_eq!(
                grant.covered_uninitialized_scopes.len(),
                2,
                "fixture: both DenyAll scopes are covered uninitialized: {grant:?}"
            );

            // Mid-connect: an unrelated composer write materializes plain
            // from the post-grant snapshot (feishu renders ON, so it is not
            // in the stored list and its grant survives the write).
            save_disabled_bundles_for(ConnectorScope::Plain, &["dingtalk".to_string()]).unwrap();
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "fixture: plain computes feishu ON by row absence behind the grant"
            );

            revoke_connect_enable(&grant).unwrap();
            let raw = store_json();
            assert!(
                raw["scopes"]["plain"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the materialized covered scope must get its deny-first row back: {raw}"
            );
            assert!(
                raw["default_off_scopes"]["plain"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the restored deny-first shape carries the registration marker: {raw}"
            );
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu"))
                    && !raw["install_default_synced"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the revoke must still strip the grant and the ledger: {raw}"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "the restored row must compute the connector OFF again"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Code)
                    .iter()
                    .any(|id| id == "feishu"),
                "the still-uninitialized covered scope denies via the expansion again"
            );

            // The restored plain row re-arms the verdict guard: a boot
            // refresh must not complete the enable over it.
            let regrant =
                crate::features::marketplace::grant_connect_enable_refresh("feishu").unwrap();
            assert!(
                !regrant.granted && !regrant.relied_standing_consent,
                "the boot refresh must not grant over the restored verdict"
            );
        });
    }

    /// Round-6 review P2: the compensating revoke owns its grant by the
    /// operation token, not the package id. A teardown + reconnect between
    /// the grant and its compensating revoke lands a fresh grant under the
    /// same package id; the stale failure arriving late must leave the
    /// replacement's consent state (grant, ledger, lifted rows) completely
    /// alone, while the replacement's OWN revoke still compensates in full.
    #[test]
    fn stale_revoke_leaves_a_replacement_grant_alone_app_composition() {
        with_temp_home("pinvou3-skillgate-revoke-stale", || {
            // plain initialized holding a MARKED feishu row (the deny-first
            // shape): operation A's grant lifts it.
            save_disabled_bundles_for(ConnectorScope::Plain, &["feishu".to_string()]).unwrap();
            let grant_a = deny_first_register_connector("feishu", true).unwrap();
            assert!(grant_a.granted, "fixture: A's grant lifts the row");
            assert_eq!(grant_a.lifted_scopes, vec!["plain".to_string()]);

            // The pack is uninstalled mid-connect: the exact teardown sweeps
            // A's grant, ledger pair, rows, and ownership token.
            crate::features::marketplace::scope::remove_bundle_from_disabled_scopes_exact("feishu")
                .unwrap();
            // B reconnects: the re-registered deny-first row (plain is
            // initialized by now, so the save writes it UNMARKED) is lifted
            // by a fresh grant under the same package id.
            save_disabled_bundles_for(ConnectorScope::Plain, &["feishu".to_string()]).unwrap();
            let grant_b = deny_first_register_connector("feishu", true).unwrap();
            assert!(grant_b.granted, "fixture: B's reconnect grants afresh");
            assert_ne!(
                grant_a.grant_token, grant_b.grant_token,
                "fixture: distinct operations must own distinct tokens"
            );

            // A's materialization failure arrives late. The stale revoke
            // must keep its hands off B's state entirely.
            revoke_connect_enable(&grant_a).unwrap();
            let raw = store_json();
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the stale revoke must not delete the replacement grant: {raw}"
            );
            assert!(
                raw["install_default_synced"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the replacement's ledger pair must survive the stale revoke: {raw}"
            );
            assert!(
                raw["scopes"]["plain"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu")),
                "the stale revoke must not restore A's lifted row over B: {raw}"
            );
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "B's successful connection must stay enabled"
            );

            // B's own compensating revoke still strips and restores in full:
            // the ownership proof is per operation, not a blanket disarm.
            revoke_connect_enable(&grant_b).unwrap();
            let raw = store_json();
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu"))
                    && !raw["install_default_synced"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the owning revoke strips its own grant and ledger: {raw}"
            );
            assert!(
                raw["scopes"]["plain"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the owning revoke restores the deny-first row: {raw}"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "the failed connect's end-state is fail-closed again"
            );
        });
    }

    /// Round-7 review P2: an overlapping completion must not lose its consent
    /// to the older in-flight operation's compensation. A's refresh grants on
    /// a fresh home and materializes (in flight); B's connect gate hits the
    /// ledger short-circuit, relies on the standing consent, and captures A's
    /// token; B completes successfully and commits the relied-upon grant. A's
    /// late materialization failure must then find the standing entry owned
    /// by no pending claim and leave B's consent state (grant + ledger +
    /// computed-ON) untouched.
    #[test]
    fn committed_relied_grant_survives_the_in_flight_revoke_app_composition() {
        with_temp_home("pinvou3-skillgate-commit-relied", || {
            // Operation A: the refresh grant lands on the fresh home (its
            // materialization is now in flight).
            let grant_a = deny_first_register_connector_refresh("feishu", true).unwrap();
            assert!(grant_a.granted, "fixture: A's refresh grant lands");
            // Operation B overlaps: the gate finds A's ledger and relies on
            // the standing consent, capturing A's token instead of granting.
            let gate_b = deny_first_register_connector("feishu", true).unwrap();
            assert!(
                !gate_b.granted,
                "fixture: B's gate declines a fresh grant over the standing ledger"
            );
            assert_eq!(
                gate_b.relied_grant_token, grant_a.grant_token,
                "B must capture the token of the grant it relies on: {gate_b:?}"
            );
            // B's tail grant is skipped the same way (the ledger stands), so
            // nothing of B's own lands — B succeeds on A's standing state.
            let tail_b = crate::features::marketplace::grant_connect_enable("feishu").unwrap();
            assert!(
                !tail_b.granted && tail_b.relied_standing_consent,
                "fixture: B's tail grant skips over the standing consent"
            );
            assert_eq!(
                tail_b.relied_grant_token, grant_a.grant_token,
                "fixture: the tail observes the same standing token the gate captured"
            );
            // B completes successfully: the relied-upon grant is committed,
            // ending A's pending ownership claim.
            let committed = crate::features::marketplace::commit_relied_connect_grant(
                "feishu",
                &gate_b.relied_grant_token,
            )
            .unwrap();
            assert_eq!(
                committed,
                crate::features::marketplace::ReliedGrantCommit::Committed,
                "the relied-upon grant must commit"
            );

            // A's materialization failure arrives late: its revoke must no
            // longer match and must leave B's consent state alone.
            revoke_connect_enable(&grant_a).unwrap();
            let raw = store_json();
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the stale revoke must not delete the committed grant: {raw}"
            );
            assert!(
                raw["install_default_synced"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the ledger pair B's success relied on must survive: {raw}"
            );
            assert!(
                raw["connect_grant_tokens"]["feishu"].is_null(),
                "the commit cleared the pending ownership token: {raw}"
            );
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "the connector must still compute ON after the stale revoke"
            );

            // A retry of the same commit declines as superseded (the grant
            // still stands, its token is gone), and an empty relied token
            // reports the no-reliance no-op.
            assert_eq!(
                crate::features::marketplace::commit_relied_connect_grant(
                    "feishu",
                    &gate_b.relied_grant_token
                )
                .unwrap(),
                crate::features::marketplace::ReliedGrantCommit::Superseded,
                "the commit is once-only: the retry finds no relied token"
            );
            assert_eq!(
                crate::features::marketplace::commit_relied_connect_grant("feishu", "").unwrap(),
                crate::features::marketplace::ReliedGrantCommit::NotRelied,
                "an empty relied token declines without touching the store"
            );
        });
    }

    /// Round-11 review P2: a completion that captured A's token must not
    /// secure (or report) success while the standing grant belongs to a
    /// newer in-flight operation C. The commit reports ReplacementPending
    /// without writing, leaving C's pending compensation armed.
    #[test]
    fn stale_commit_leaves_a_replacement_owner_alone_app_composition() {
        with_temp_home("pinvou3-skillgate-commit-stale", || {
            let grant_a = deny_first_register_connector_refresh("feishu", true).unwrap();
            assert!(grant_a.granted, "fixture: A's refresh grant lands");
            let gate_b = deny_first_register_connector("feishu", true).unwrap();
            assert_eq!(
                gate_b.relied_grant_token, grant_a.grant_token,
                "fixture: B relies on A's grant"
            );
            // Mid-flight: the teardown sweeps A's consent entirely, then C
            // reconnects and grants afresh under the same package id.
            crate::features::marketplace::scope::remove_bundle_from_disabled_scopes_exact("feishu")
                .unwrap();
            let grant_c = deny_first_register_connector("feishu", true).unwrap();
            assert!(grant_c.granted, "fixture: C's reconnect grants afresh");
            assert_ne!(
                grant_c.grant_token, grant_a.grant_token,
                "fixture: distinct operations must own distinct tokens"
            );
            // B completes and tries to commit — against the token it relied
            // on. The standing entry is C's now, so the commit must report
            // the pending replacement (the caller declines the success) and
            // write nothing.
            let committed = crate::features::marketplace::commit_relied_connect_grant(
                "feishu",
                &gate_b.relied_grant_token,
            )
            .unwrap();
            assert_eq!(
                committed,
                crate::features::marketplace::ReliedGrantCommit::ReplacementPending,
                "the commit must report the rollback-capable replacement, not a secured consent"
            );
            let raw_mid = store_json();
            assert_eq!(
                raw_mid["connect_grant_tokens"]["feishu"],
                serde_json::json!(grant_c.grant_token),
                "the declined commit must leave C's pending compensation armed: {raw_mid}"
            );

            // C's own failure compensation still works in full.
            revoke_connect_enable(&grant_c).unwrap();
            let raw = store_json();
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_none_or(|ids| ids.iter().all(|id| id != "feishu"))
                    && !raw["install_default_synced"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu")))
                    && raw["connect_grant_tokens"]["feishu"].is_null(),
                "the owning revoke strips C's grant, ledger, and token: {raw}"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "C's failed connect ends fail-closed"
            );
        });
    }

    /// Round-8 review P2, the reverse lock order at the unit level: A's
    /// compensating revoke wins the commit race. B captures A's standing
    /// token, and A's late materialization failure strips the grant + ledger
    /// BEFORE B's commit runs — the commit must then report the loss
    /// (`GrantLost`) and write nothing, leaving the post-revoke fail-closed
    /// shape untouched.
    #[test]
    fn revoked_relied_grant_reports_lost_and_commits_nothing_app_composition() {
        with_temp_home("pinvou3-skillgate-commit-lost", || {
            let grant_a = deny_first_register_connector_refresh("feishu", true).unwrap();
            assert!(grant_a.granted, "fixture: A's refresh grant lands");
            let gate_b = deny_first_register_connector("feishu", true).unwrap();
            assert_eq!(
                gate_b.relied_grant_token, grant_a.grant_token,
                "fixture: B relies on A's grant"
            );

            // A's materialization failure lands first: its compensating
            // revoke strips the grant, ledger, and ownership token B relied
            // on, before B ever commits.
            revoke_connect_enable(&grant_a).unwrap();

            let committed = crate::features::marketplace::commit_relied_connect_grant(
                "feishu",
                &gate_b.relied_grant_token,
            )
            .unwrap();
            assert_eq!(
                committed,
                crate::features::marketplace::ReliedGrantCommit::GrantLost,
                "the commit must report the vanished reliance, not a standing grant"
            );
            // The lost report must not write: the post-revoke fail-closed
            // shape stands untouched (the uninitialized scopes deny on the
            // fly now that the grant is gone).
            let raw = store_json();
            assert!(
                raw["connect_granted"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().all(|id| id != "feishu"))
                    && raw["connect_grant_tokens"]["feishu"].is_null()
                    && !raw["install_default_synced"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| entry.as_str().is_some_and(|s| s.ends_with(":feishu"))),
                "the lost commit must leave the compensated store alone: {raw}"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .iter()
                    .any(|id| id == "feishu"),
                "the connector must end computed-OFF (the DenyAll expansion denies it)"
            );
        });
    }

    /// Round-3 review MINOR: the lift records WHERE it found a registration
    /// marker, and the revoke restores a marker only there — the restoration
    /// is attribution-faithful on both cohorts. (a) An unmarked verdict row
    /// must come back unmarked; (b) a markered deny-first row keeps its
    /// marker.
    #[test]
    fn revoke_restores_markers_only_where_the_lift_found_one_app_composition() {
        use crate::features::marketplace::scope::load_disabled_bundles_file;

        // (a) The unmarked verdict cohort.
        with_temp_home("pinvou3-skillgate-revoke-marker-unmarked", || {
            save_disabled_bundles_for(ConnectorScope::Plain, &[]).unwrap();
            save_disabled_bundles_for(ConnectorScope::Plain, &["feishu".to_string()]).unwrap();
            let file = load_disabled_bundles_file();
            assert!(
                !file
                    .default_off_scopes
                    .get("plain")
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "fixture: an entering row carries no marker: {file:?}"
            );
            let grant = deny_first_register_connector("feishu", true).unwrap();
            assert!(
                grant.lifted_markers.is_empty(),
                "fixture: the lift found no marker: {grant:?}"
            );

            revoke_connect_enable(&grant).unwrap();
            let file = load_disabled_bundles_file();
            assert!(
                file.scopes
                    .get("plain")
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the verdict row must be restored: {file:?}"
            );
            assert!(
                !file
                    .default_off_scopes
                    .get("plain")
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the restored verdict must stay unmarked — a marker would downgrade it \
                 to a liftable install default: {file:?}"
            );
        });

        // (b) The markered deny-first cohort keeps its marker.
        with_temp_home("pinvou3-skillgate-revoke-marker-markered", || {
            let store = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::write(
                &store,
                r#"{"scopes":{"plain":["feishu"]},"default_off_scopes":{"plain":["feishu"]},"initialized":["plain"]}"#,
            )
            .unwrap();
            let grant = deny_first_register_connector("feishu", true).unwrap();
            assert_eq!(grant.lifted_markers, vec!["plain".to_string()]);

            revoke_connect_enable(&grant).unwrap();
            let file = load_disabled_bundles_file();
            assert!(
                file.default_off_scopes
                    .get("plain")
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the markered registration restores with its marker: {file:?}"
            );
        });
    }

    /// The composer toggle-off naming the id strips the grant and writes an
    /// UNMARKED row while the grant's ledger pairs survive — the exact shape
    /// that makes the verdict reconnect-proof. The revoke's grant-consumed
    /// predicate must see the gone grant and leave the newer verdict alone:
    /// no ledger strip (which would let a reconnect lift the verdict), no
    /// marker re-add (which would downgrade the explicit verdict).
    #[test]
    fn revoke_leaves_a_consumed_grant_alone_app_composition() {
        use crate::features::marketplace::scope::load_disabled_bundles_file;

        with_temp_home("pinvou3-skillgate-revoke-consumed", || {
            // plain initialized holding a MARKED feishu row (the deny-first
            // shape): the fresh-home save seeds the marker from the expansion.
            save_disabled_bundles_for(ConnectorScope::Plain, &["feishu".to_string()]).unwrap();
            let grant = deny_first_register_connector("feishu", true).unwrap();
            assert!(grant.granted, "fixture: the gesture lifts the stale row");
            assert_eq!(grant.lifted_scopes, vec!["plain".to_string()]);
            assert_eq!(grant.lifted_markers, vec!["plain".to_string()]);

            // Mid-connect: the user toggles feishu OFF again. The whole-list
            // write strips the grant, writes an unmarked row (the existing
            // markers were lifted, so nothing is retained), and keeps the
            // grant-era ledger pairs.
            save_disabled_bundles_for(ConnectorScope::Plain, &["feishu".to_string()]).unwrap();
            {
                let file = load_disabled_bundles_file();
                assert!(
                    !file
                        .default_off_scopes
                        .get("plain")
                        .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                    "fixture: the toggle-off is an explicit verdict, not a default: {file:?}"
                );
                assert!(
                    file.install_default_synced
                        .iter()
                        .any(|entry| entry == "plain:feishu"),
                    "fixture: the toggle-off keeps the ledger pair: {file:?}"
                );
                assert!(
                    !file.connect_granted.iter().any(|id| id == "feishu"),
                    "fixture: the toggle-off stripped the grant: {file:?}"
                );
            }

            revoke_connect_enable(&grant).unwrap();
            let file = load_disabled_bundles_file();
            assert!(
                file.scopes
                    .get("plain")
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the explicit verdict row must survive the compensation: {file:?}"
            );
            assert!(
                !file
                    .default_off_scopes
                    .get("plain")
                    .is_some_and(|ids| ids.iter().any(|id| id == "feishu")),
                "the compensation must not re-add a marker over the explicit verdict: {file:?}"
            );
            assert!(
                file.install_default_synced
                    .iter()
                    .any(|entry| entry == "plain:feishu"),
                "the compensation must not strip the ledger pair that makes the verdict \
                 reconnect-proof: {file:?}"
            );
        });
    }
}
