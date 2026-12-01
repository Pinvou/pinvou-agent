use super::*;
use crate::platform::credential_store::{CredentialReference, CredentialState};
use crate::platform::test_support::with_temp_home;

fn model(id: &str) -> SavedModel {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "name": id,
        "preset": "openai_compatible",
        "provider_kind": "custom",
        "model": format!("{id}-wire"),
        "base_url": "http://127.0.0.1:8000/v1"
    }))
    .unwrap()
}

fn bridge(primary: SavedModel) -> Pinvou3Bridge {
    super::probed_facts_wiring_tests::wiring_bridge(primary)
}

fn local_fixture() -> (Pinvou3Bridge, PreparedRuntimeModel) {
    let mut primary = model("primary");
    primary.vision_model_id = Some("vision".into());
    let mut bridge = bridge(primary.clone());
    bridge.prefs.advanced.saved_models = vec![primary.clone(), model("vision"), model("other")];
    (bridge, PreparedRuntimeModel::unchanged(primary))
}

fn saved_vision(bridge: &mut Pinvou3Bridge) -> &mut SavedModel {
    bridge
        .prefs
        .advanced
        .saved_models
        .iter_mut()
        .find(|model| model.id == "vision")
        .unwrap()
}

fn state(
    prepared: &PreparedRuntimeModel,
    bridge: &Pinvou3Bridge,
    revisions: &ModelUpdateRevisions,
) -> PreparedRuntimeState {
    PreparedRuntimeState::from_bridge(prepared.clone(), bridge, revisions)
}

#[test]
fn local_vision_changes_invalidate_the_primary_and_keep_its_explicit_selection() {
    let (bridge, prepared) = local_fixture();
    let revisions = ModelUpdateRevisions::default();
    let previous = state(&prepared, &bridge, &revisions);
    let changes: [(&str, fn(&mut SavedModel)); 4] = [
        ("route", |model| {
            model.base_url = "http://127.0.0.1:8001/v1".into();
        }),
        ("wire model", |model| model.model = "upgraded-wire".into()),
        ("context", |model| {
            model.context_window_tokens = Some(262144)
        }),
        ("credential metadata", |model| {
            model.credential_ref = Some(CredentialReference::for_model("vision"));
            model.credential_state = CredentialState::Configured;
            model.has_secret = true;
        }),
    ];
    for (change, mutate) in changes {
        let mut latest_bridge = bridge.clone();
        mutate(saved_vision(&mut latest_bridge));
        let latest = state(&prepared, &latest_bridge, &revisions);
        assert!(
            !entry_is_fresh(latest.requires_rebuild_from(&previous), 0, 0),
            "a changed vision {change} must rebuild the dependent primary engine"
        );
        assert_eq!(
            latest.prepared.model.vision_model_id.as_deref(),
            Some("vision"),
            "rebuilding must preserve the user's explicit vision selection"
        );
    }
}

#[test]
fn store_reenable_revision_rebuilds_only_sessions_depending_on_that_vision_model() {
    let (mut bridge, prepared) = local_fixture();
    let revisions = ModelUpdateRevisions::default();
    let previous = state(&prepared, &bridge, &revisions);
    let mut unrelated = PreparedRuntimeModel::unchanged(model("unrelated-primary"));
    let unrelated_previous = state(&unrelated, &bridge, &revisions);
    revisions.bump("vision"); // The same notification as a same-route successful enable.
    assert!(state(&prepared, &bridge, &revisions).requires_rebuild_from(&previous));
    assert!(
        !state(&unrelated, &bridge, &revisions).requires_rebuild_from(&unrelated_previous),
        "a model that does not use this fallback must keep its engine"
    );

    unrelated.model.vision_model_id = Some("other".into());
    let other_previous = state(&unrelated, &bridge, &revisions);
    saved_vision(&mut bridge).model = "new-store-wire".into();
    revisions.bump("vision");
    assert!(!state(&unrelated, &bridge, &revisions).requires_rebuild_from(&other_previous));
}

#[test]
fn rebuilt_image_tool_and_reuse_snapshot_share_the_latest_selected_vision_route() {
    with_temp_home("vision-dependency-spawn-config", || {
        let (mut bridge, mut prepared) = local_fixture();
        // Runtime preparation may choose another fallback before finalize copies
        // the primary into the bridge. Snapshot the prepared choice, not the
        // bridge's older session_model.
        prepared.model.vision_model_id = Some("other".into());
        let other = bridge
            .prefs
            .advanced
            .saved_models
            .iter_mut()
            .find(|model| model.id == "other")
            .unwrap();
        other.base_url = "http://127.0.0.1:8002/v1".into();
        other.model = "selected-wire".into();
        let prepared_state = state(&prepared, &bridge, &ModelUpdateRevisions::default());
        let dependency = prepared_state.vision_dependency.as_ref().unwrap();
        assert_eq!(dependency.model.id, "other");
        apply_prepared_runtime_model(&mut bridge, &prepared);
        let spawned = bridge.build_engine_config().vision_config.unwrap();
        assert_eq!(spawned.model, dependency.model.model);
        assert_eq!(
            spawned.base_url.as_deref(),
            Some(dependency.model.base_url.as_str())
        );
        assert_eq!(
            bridge
                .session_model
                .as_ref()
                .unwrap()
                .vision_model_id
                .as_deref(),
            Some("other")
        );
    });
}

#[test]
fn deleting_an_explicit_saved_vision_dependency_invalidates_the_existing_image_tool() {
    let (mut bridge, prepared) = local_fixture();
    let revisions = ModelUpdateRevisions::default();
    let previous = state(&prepared, &bridge, &revisions);
    bridge
        .prefs
        .advanced
        .saved_models
        .retain(|model| model.id != "vision");
    let removed = state(&prepared, &bridge, &revisions);
    assert!(removed.vision_dependency.is_none());
    assert!(removed.requires_rebuild_from(&previous));
    assert_eq!(
        removed.prepared.model.vision_model_id.as_deref(),
        Some("vision")
    );
}
