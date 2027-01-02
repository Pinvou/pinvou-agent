/**
 * settings feature for the Tauri bridge.
 * Registered before bridge.js builds the backwards-compatible facade.
 */
(function (root) {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim classic-script artifact; strict mode is part of the payload
  "use strict";
  // biome-ignore lint/suspicious/noAssignInExpressions: registry bootstrap of the verbatim payload; splitting statements would diverge from the artifact
  const registry = root.__PINVOU_TAURI_BRIDGE_FEATURES__ = root.__PINVOU_TAURI_BRIDGE_FEATURES__ || {};
  registry["settings"] = function (context) {let pinvouSharedtauriSettingsCache = null;
function pinvouSharedtauriSettings() {
  if (!pinvouSharedtauriSettingsCache) pinvouSharedtauriSettingsCache = window.PinvouBridgeShared.create("tauriSettings", { state, invoke, notify, settingsWriteQueue: { get value() { return settingsWriteQueue; }, set value(v) { settingsWriteQueue = v; } }, modelsLoadSeq: { get value() { return modelsLoadSeq; }, set value(v) { modelsLoadSeq = v; } }, loadSessionModel, setActiveModel });
  return pinvouSharedtauriSettingsCache;
}


    const state = context.state;
    const notify = context.notify;
    const invoke = context.invoke;
    const listen = context.listen;
  // ── Settings ─────────────────────────────────────────────────────
  // 桌宠开关由 Rust set_pet_enabled 直接写盘(设置页/宠物右键/快捷图标共用),
  // 这里同步进内存副本，保证设置界面立即反映专用命令返回的桌宠状态。
  listen("pet:enabled_changed", function (e) {
    if (state.settings) {
      state.settings.pet = Object.assign({}, state.settings.pet || {}, {
        enabled: !!(e.payload && e.payload.enabled),
      });
      notify();
    }
  });

  listen("pet:selected_changed", function (e) {
    const selectedPet = e.payload && e.payload.selected_pet;
    if (typeof selectedPet === "string") {
      state.selectedPet = selectedPet;
      notify();
    }
  });

async function loadSettings() { return pinvouSharedtauriSettings().loadSettings(); }
async function loadSelectedPet() { return pinvouSharedtauriSettings().loadSelectedPet(); }
async function setSelectedPet(id) { return pinvouSharedtauriSettings().setSelectedPet(id); }
async function loadEffectiveModelConfig(...args) { return pinvouSharedtauriSettings().loadEffectiveModelConfig.apply(null, args); }
  let settingsWriteQueue = Promise.resolve();
function enqueueSettingsWrite(write) { return pinvouSharedtauriSettings().enqueueSettingsWrite(write); }
  async function saveSettings(patch) {
    return enqueueSettingsWrite(async function () {
      try {
        state.settings = await invoke("update_settings", { patch });
        await loadEffectiveModelConfig();
        notify();
        return true;
      } catch (e) {
        console.warn("save settings failed", e);
        return false;
      }
    });
  }
  async function saveSearchSettings(search) {
    return enqueueSettingsWrite(async function () {
      try {
        state.settings = await invoke("update_search_settings", { search });
        await loadEffectiveModelConfig();
        notify();
        return true;
      } catch (e) {
        console.warn("save search settings failed", e);
        return { ok: false, error: String((e && e.message) || e) };
      }
    });
  }
  async function saveSearchSettingsAndRestart(search) {
    return enqueueSettingsWrite(async function () {
      try {
        await invoke("save_search_settings_and_restart", { search });
        return true;
      } catch (e) {
        console.warn("save search settings and restart failed", e);
        return { ok: false, error: String((e && e.message) || e) };
      }
    });
  }

async function submitFeedback(request) { return pinvouSharedtauriSettings().submitFeedback(request); }
async function discoverLocalVllm(request) { return pinvouSharedtauriSettings().discoverLocalVllm(request); }

  // 当前有效模型的图片输入能力(普通会话选图即时警告用);后端按会话模型绑定解析。
async function getImageInputCapability(...args) { return pinvouSharedtauriSettings().getImageInputCapability(...args); }

  // ── 模型列表(「添加模型」方案)─────────────────────────────────
  // Whole-list reload: when save/delete/switch chain loadModels calls concurrently, an older list must not
  // overwrite a newer one (audit b). The last request sequence wins.
  let modelsLoadSeq = 0;
async function loadModels() { return pinvouSharedtauriSettings().loadModels(); }
function readPublishedModelsEvidence() { return pinvouSharedtauriSettings().readPublishedModelsEvidence(); }
function readLastSuccessfulModelsEvidence() { return pinvouSharedtauriSettings().readLastSuccessfulModelsEvidence(); }
function readModelsReadGeneration() { return pinvouSharedtauriSettings().readModelsReadGeneration(); }
  // model 对象字段须与 Rust 侧 SavedModel 的 serde 契约逐字段一致(snake_case):
  // 字段清单以 src-tauri/src/platform/prefs/mod.rs 的 SavedModel 定义为准,此处
  // 不逐一列举以免两处漂移。
 async function saveModel(model, options) {
   // options.deferRefresh (round-1 review M9): the batch add-all loop saves
   // up to 100 rows back-to-back; skipping the three reloads per row avoids a
   // 100x IPC storm. The caller reloads once via reloadSavedModels() when the
   // loop finishes. Default (no options) keeps the save-then-refresh chain
   // every single-row caller relies on.
   // options.editIntent (review P2): the editor passes the edit-vs-add
   // intent through to the native writer — an edit whose selected id has
   // vanished must be rejected, not folded into an identity hit. The key
   // is camelCase: Tauri's top-level command arguments decode under their
   // camelCase spelling (the same convention probe_local_server_kind's
   // baseUrl/modelId/noAuth payload uses); a snake_case key decodes as
   // absent and the native guard would never fire.
   try {
     await invoke("save_model", { model, editIntent: !!(options && options.editIntent) });
   } catch (saveError) {
     // Quarantine recovery (PR #1014 round-2): the localized quarantine copy
     // tells the user to reopen Settings and re-add from the model list, but
     // the native writer moved the unparseable settings aside into fresh
     // defaults while the stale in-memory list still shows the removed
     // record. Best-effort refresh the model list and settings before
     // rethrowing so the recovery instructions actually work; a failed
     // refresh must never mask the original save refusal.
     // Removed-record recovery (PR #1014 round-6 review): the
     // record_removed_during_edit refusal has the same stale-list shape —
     // another writer removed the selected record while this editor was
     // open, the native writer refused the edit, and the display list
     // still shows the removed row. Reopening the list would then reuse
     // the stale row (the same edit refuses again) and the duplicate
     // check would block re-adding the same identity. Refresh models +
     // settings on that token too, so the authoritative list (which no
     // longer contains the removed record) backs the copy's edit/re-add
     // instructions; duplicate protection itself stays untouched.
     // Replaced-source recovery (PR #1014 round-7 review): the
     // settings_read_source_replaced copy sends the user to "reload the app
     // (or close and reopen Settings) and check the current settings.json
     // and the model list" — but no read ever failed on this path (the stale
     // in-memory list was loaded successfully before another writer replaced
     // the file), so no degraded banner arms and reopening remounts the SAME
     // cached list. The stale row also keeps the editor's seeds stale: with
     // the file's record now carrying a different output limit, a name-only
     // edit would write the cached value back. Refresh models + settings on
     // that token too, so the authoritative list backs the copy's
     // instruction. A FAILED refresh read is handled explicitly by the shared
     // loader: it clears the displayed list and sets the failed marker that
     // arms the degraded banner + retry button, while the original refusal
     // still surfaces to the editor.
     // Source-changed recovery (PR #1014 round-7 review item 2): the
     // settings_read_source_changed refusal (live bytes diverged before any
     // backup copy was attempted) carries the same reload-and-check-the-list
     // guidance with the same stale-list shape, so it rides the same refresh.
     const saveErrorMessage = String((saveError && saveError.message) || saveError);
     if (
       saveErrorMessage.includes("[refusal:settings_read_quarantined]")
       || saveErrorMessage.includes("[refusal:record_removed_during_edit]")
       || saveErrorMessage.includes("[refusal:settings_read_source_replaced]")
       || saveErrorMessage.includes("[refusal:settings_read_source_changed]")
     ) {
       try {
         await loadModels();
         await loadSettings();
       } catch (reloadError) {
         console.warn("[settings] model list refresh after a quarantine, removed-record, replaced-source or source-changed refusal failed", reloadError);
       }
     }
     throw saveError;
   }
   if (options && options.deferRefresh) return { refresh: 'deferred' };
   // Chain-end verdict (review P2, late compound-save completion): loadModels
   // starts AFTER the upsert resolves, so an ACCEPTED response is a confirmed
   // post-upsert observation. A successful accepted list that lacks the
   // saved identity means the record was deleted inside the refresh tail —
   // the caller must not book that identity into its settled-but-unlisted
   // registry, because no later successful list can ever contain it and the
   // reservation would block a legitimate re-add until reload. A failed
   // accepted read keeps the caller booking (protect the genuinely committed
   // but unlisted save, r3 lane G) while granting the absence floor: any
   // later accepted successful list reflects a read that started after this
   // chain's loadModels started, i.e. after the upsert, so an absent
   // identity there is a deleted one.
   // A SUPERSEDED read (review round 10 P2: a concurrent newer loadModels
   // started before ours resolved — last-write-wins discards our response
   // without publishing anything) publishes nothing — but the chain-end
   // state may meanwhile have been republished by that newer request's own
   // accepted response (review round 11 P2: N+1 lands [B,A], the user then
   // deletes A whose newer refresh lands [B], and only then does our tail
   // finish — the published world is a confirmed post-upsert post-delete
   // observation, and treating our superseded read as "no evidence" would
   // strand the reservation for a record the accepted list already proves
   // deleted). Classify by published generation: when the last accepted
   // publication used a seq GREATER than our own request's seq, it started
   // after our chain handed its seq — i.e. after the upsert completed — so
   // it is a confirmed post-upsert observation and its absence IS deletion;
   // otherwise the published world predates our read (still the pre-upsert
   // accepted write) and absence there is not evidence. A failed published
   // read stays without evidence too.
   // The superseded classification must read LIVE evidence (review round 12
   // P2): the discarded return's published* fields are a snapshot captured
   // when loadModels returned — publications accepted DURING the remaining
   // refresh below (that newer chain's own accepted read, the user's delete
   // of the just-saved record) are invisible to it, so the original schedule
   // (N returns discarded first; N+1 and the delete publish while get_settings
   // is still pending) still stranded the reservation. Read the shared
   // closure's current accepted state at chain completion instead: no extra
   // read is issued and the request sequence stays fixed; the publication
   // counter is monotonic, so the live values never lag the snapshot.
   // Round-36 review (zhuowp P2-3, confirmed deletion through the rest of
   // a single save): the ACCEPTED tail list can still be an EARLIER
   // present row — a newer accepted read may confirm a deletion while the
   // chain is still completing, and a later display refresh failing does
   // not un-publish that confirmation. Snapshot the accepted state before
   // the tail and classify against the retained evidence at completion:
   // whenever the newest accepted publication moved past our pre-tail
   // read, its list outranks the stale tail row.
   const evidenceBeforeTail = readLastSuccessfulModelsEvidence();
   const tail = await loadModels();
   const superseded = !tail || !tail.accepted;
   const listFailed = !superseded && tail.failed === true;
   // (classification below reconciles against the retained accepted state —
   // restored after the mutation verification)
   await loadSettings();
   await loadEffectiveModelConfig();
   if (superseded) {
     // Round-36 review (J+zhuowp P2, round two): a FAILED display read
     // (fallback/catch) clears the display list yet still advances the
     // published seq — the published evidence cannot distinguish a
     // confirmed deletion from a swallowed display failure. Reconcile the
     // superseded completion against the last SUCCESSFUL read (kept with
     // its own request order, independently of the display failure): if it
     // covers our request (newer seq) and omits the identity, the deletion
     // is confirmed even though the latest display read failed.
     const live = readLastSuccessfulModelsEvidence();
     if (live.seq > tail.requestedSeq) {
       return { refresh: 'ok', models: live.models, requestedSeq: live.seq };
     }
     return { refresh: 'superseded', requestedSeq: tail.requestedSeq };
   }
   // Round-36 review (zhuowp P2-3): the same reconciliation for accepted
   // completions — if a successful read newer than our pre-tail snapshot
   // already classified the identity, its list outranks our tail outcome.
   const evidenceAfter = readLastSuccessfulModelsEvidence();
   if (evidenceAfter.seq > evidenceBeforeTail.seq) {
     return { refresh: 'ok', models: evidenceAfter.models, requestedSeq: evidenceAfter.seq };
   }
   return listFailed
     ? { refresh: 'failed', requestedSeq: tail.requestedSeq }
     : { refresh: 'ok', models: tail.models, requestedSeq: tail.requestedSeq };
 }
// Post-batch refresh twin of saveModel's reload tail (round-1 review M9):
// exactly the three loaders the save chain runs, executed once for the whole
// confirmed add-all batch.
async function reloadSavedModels() {
  // The list read's outcome rides back to the caller (review P2): loadModels
  // resolves — never rejects — a degraded read as { failed: true } after
  // clearing the displayed list, so a batch save that only watched for
  // rejections reported ordinary success while the refreshed rows were
  // missing from view.
  const listOutcome = await loadModels();
  await loadSettings();
  await loadEffectiveModelConfig();
  return listOutcome;
}
async function revealModelApiKey(id) { return pinvouSharedtauriSettings().revealModelApiKey(id); }
 async function deleteModel(id) {
   await invoke("delete_model", { id });
   await loadModels();
   await loadSettings();
   await loadEffectiveModelConfig();
  }
  async function setActiveModel(id) {
    await invoke("set_active_model", { id });
    await loadModels();
    await loadSettings();
    await loadEffectiveModelConfig();
  }
  // 读某会话当前绑定的模型 id(切会话时刷新 chip)。
  async function loadSessionModel(sessionId) {
    const requestedSessionId = sessionId || null;
    const results = await Promise.all([
      requestedSessionId
        ? invoke("get_session_model_id", { sessionId: requestedSessionId }).catch(function () { return null; })
        : Promise.resolve(null),
      invoke("get_effective_model_config", { sessionId: requestedSessionId }).catch(function () { return null; }),
    ]);
    if (requestedSessionId !== (state.activeSessionId || null)) return;
    state.currentSessionModelId = results[0];
    state.effectiveModelConfig = results[1];
    notify();
  }
  // 切当前会话模型(chip 热切)。无 session(草稿态)时改全局默认。
async function switchModel(sessionId, modelId) { return pinvouSharedtauriSettings().switchModel(sessionId, modelId); }
async function testModelConnection(baseUrl, apiKey, modelId, noAuth) { return pinvouSharedtauriSettings().testModelConnection(baseUrl, apiKey, modelId, noAuth); }
  // 测试图片输入能力(设计 §7.3):用当前表单的 model/base_url/key 发一张内置纯色图,
  // 仅由模型编辑弹窗主动点击触发,无任何启动/定时自动测试。
async function testImageInputCapability(model, baseUrl, apiKey, modelId, noAuth) { return pinvouSharedtauriSettings().testImageInputCapability(model, baseUrl, apiKey, modelId, noAuth); }
// 端点模型自动发现(冻结契约 §2.5):probe_endpoint_models。失败必须 reject
// 穿透,由 SettingsView 归一为三语 connectionMessages 提示。
async function probeEndpointModels(request) { return pinvouSharedtauriSettings().probeEndpointModels(request); }
  async function probeLocalServerKind(baseUrl, apiKey, modelId, noAuth) {
    // 本地/内网 OpenAI 兼容端点的服务类型探测（vllm/ollama/lmstudio/generic）。
    // Rust 侧按 base_url TTL 缓存；命令失败（老版本桌面/命令被拒）在这里 reject，
    // 由消费方 catch 降级为「未知」——吞错伪造成 generic 会让 UI 误报
    // 「该端点不支持思考档位调节」（localProbeTiersForKind('generic') 为 null）。
    // apiKey/modelId follow testModelConnection: a freshly typed form key
    // wins, otherwise the saved credential is read — authenticated vLLM
    // (--api-key) 401s on /v1/models, so probing without credentials
    // misclassifies the authenticated endpoint as generic. noAuth follows the
    // same command: the form's keyless posture suppresses both credential
    // sources for the automatic probe (same caliber as the two test buttons).
    return invoke("probe_local_server_kind", {
      baseUrl,
      apiKey: apiKey || null,
      modelId: modelId || null,
      noAuth: !!noAuth,
    });
  }

  // ── Global bring-to-front shortcut ────────────────────────────────
  // The dedicated Rust command set_global_shortcut_config exclusively owns
  // registration and persistence (update_settings is never used): success =
  // status "registered"/"disabled", and a committed save always reports the
  // accelerator disk now holds — including a disabled save, which may itself
  // have changed the stored combo (null remains possible on
  // "invalid"/"conflict", i.e. nothing was persisted). "invalid"/"conflict"
  // mean the registration was refused (conflict's message is technical
  // detail, console only; the UI shows localized copy). Hard failures (IPC
  // exceptions) resolve null so the caller can roll its toggle back and show
  // the generic failure copy.
  function setGlobalShortcutConfig(enabled, accelerator) {
    const sync = function () {
      return invoke("set_global_shortcut_config", { enabled: !!enabled, accelerator: String(accelerator || "") });
    };
    // Retry once on any invocation failure — a transient IPC error, or a
    // Rust-side persist failure (which rolls the registration back before
    // returning Err). The full re-apply is safe: apply_config is idempotent
    // per (enabled, accelerator) and disk stays authoritative (same shape as
    // setVoiceShortcutEnabled); on persistent failure return null so the
    // caller can roll its optimistic state back. On success the authoritative
    // response is mirrored into state.settings so a settings-page remount
    // reads the persisted combo instead of the startup snapshot.
    return sync().then(function (result) { return applyGlobalShortcutResult(result, enabled); }, function (error) {
      console.warn("[settings] global shortcut config sync failed, retrying once", error);
      return sync().then(function (result) { return applyGlobalShortcutResult(result, enabled); }, function (retryError) {
        console.warn("[settings] global shortcut config sync failed after retry", retryError);
        return null;
      });
    });
  }
  function applyGlobalShortcutResult(result, enabled) {
    if (!result || typeof result.status !== "string") return null;
    if (result.status !== "registered" && result.status !== "disabled") return result;
    if (state.settings) {
      // Same mechanics as the pet:enabled_changed listener above: the bridge
      // owns its settings slice; the React layer only reads it. Mirror the
      // accelerator whenever Rust reports one — a disabled save reports the
      // combo it just persisted, so the next toggle submits it instead of a
      // stale mirror. (A missing accelerator must never regress the snapshot
      // to the raw input.)
      const mirror = { global_shortcut_enabled: !!enabled };
      if (typeof result.accelerator === "string" && result.accelerator) {
        mirror.global_shortcut_accelerator = result.accelerator;
      }
      state.settings = Object.assign({}, state.settings, mirror);
      notify();
    }
    return result;
  }

  // ── Builtin feature toggles (docs/builtin-toolset-contract.md hook) ──────
  // list_builtin_features is consumed by ChatView (the session-mention feature
  // gate, PR #586); set_builtin_feature_enabled only wraps the command channel
  // for future per-feature settings pages — no consumer yet, no UI.
  async function listBuiltinFeatures() {
    return invoke("list_builtin_features");
  }
  // The Rust command takes `feature_id` (app/commands/builtin.rs); Tauri v2
  // converts camelCase JS keys to snake_case, so the payload must use
  // `featureId` — same convention as get_effective_model_config({ sessionId }).
  async function setBuiltinFeatureEnabled(id, enabled) {
    return invoke("set_builtin_feature_enabled", { featureId: id, enabled });
  }

    return {
      loadSettings,
      loadSelectedPet,
      setSelectedPet,
      loadEffectiveModelConfig,
      saveSettings,
      saveSearchSettings,
      saveSearchSettingsAndRestart,
      submitFeedback,
      discoverLocalVllm,
      getImageInputCapability,
      loadModels,
      readPublishedModelsEvidence,
      readLastSuccessfulModelsEvidence,
      readModelsReadGeneration,
      saveModel,
      reloadSavedModels,
      revealModelApiKey,
      deleteModel,
      setActiveModel,
      loadSessionModel,
      switchModel,
      testModelConnection,
      testImageInputCapability,
      probeEndpointModels,
      probeLocalServerKind,
      setGlobalShortcutConfig,
      listBuiltinFeatures,
      setBuiltinFeatureEnabled
    };
  };
})(window);
