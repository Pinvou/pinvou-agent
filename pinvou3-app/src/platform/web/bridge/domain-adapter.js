/**
 * Adapt the Web transport to the same domain API and state slices consumed by
 * the desktop UI. The legacy flat object stays private to this platform layer.
 */
(function () {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim copy of a classic script; strict mode is the payload
  "use strict";

  const platform = window.PinvouPlatform;
  if (!platform || (platform.kind !== "web" && platform.isWeb !== true)) return;

  const flat = window.TauriBridge;
  if (!flat || !flat.available || typeof flat.getState !== "function") return;

  // FE14 wave 5：fields 注册表统一用 shared/bridge-shared-helpers.js 的
  // STATE_SLICE_FIELDS（与桌面 lane 同一份常量）。projects 域为桌面专属
  // (整域不出现在 bridgeDomainContract 的 Web 域面)，但 APP_BRIDGE_STATE_DOMAINS
  // 的订阅列表双端共享；表内的 projects 空桩条目防止启动期 getMany 抛
  // "Unknown Tauri bridge state slice: projects"(栈内 #448 的根因)。
  const fields = window.PinvouBridgeShared.STATE_SLICE_FIELDS;
  function clone(value) {
    if (typeof structuredClone === "function") {
      try { return structuredClone(value); } catch { /* silently fall back to JSON */ } // safari14-ok: typeof-guarded with JSON fallback
    }
    return JSON.parse(JSON.stringify(value));
  }

  function pick(full, domainName) {
    const names = fields[domainName];
    if (!names) throw new Error("Unknown Tauri bridge state slice: " + domainName);
    const result = {};
    names.forEach(function (name) { result[name] = full[name]; });
    return result;
  }

  // The Web transport structurally shares unchanged subtrees between its
  // immutable snapshots. Compare only this domain's registered fields so a
  // chat publication does not hand settings/models subscribers a fresh outer
  // object and force an unrelated React render. Callbacks still run for every
  // transport publication, matching the desktop bridge contract; React can
  // bail out through the stable snapshot identity.
  function stablePick(domainName) {
    const names = fields[domainName];
    if (!names) throw new Error("Unknown Tauri bridge state slice: " + domainName);
    let lastSlice = null;
    return function (full) {
      if (lastSlice) {
        let isUnchanged = true;
        for (let fieldIndex = 0; fieldIndex < names.length; fieldIndex++) {
          const name = names[fieldIndex];
          if (!Object.is(full[name], lastSlice[name])) {
            isUnchanged = false;
            break;
          }
        }
        if (isUnchanged) return lastSlice;
      }
      lastSlice = Object.freeze(pick(full, domainName));
      return lastSlice;
    };
  }

  function get(domainName) {
    return clone(pick(flat.getState(), domainName));
  }

  function getMany(domains) {
    if (!Array.isArray(domains) || domains.length === 0) throw new Error("Tauri bridge state.getMany requires at least one domain");
    const full = flat.getState();
    const result = {};
    domains.forEach(function (domainName) { Object.assign(result, pick(full, domainName)); });
    return clone(result);
  }

  function subscribe(domainName, callback) {
    get(domainName);
    const stable = stablePick(domainName);
    return flat.subscribe(function (full) {
      callback(stable(full));
    });
  }

  function subscribeMany(domains, callback) {
    getMany(domains);
    const stables = {};
    domains.forEach(function (domainName) { stables[domainName] = stablePick(domainName); });
    const lastSlices = [];
    let lastResult = null;
    return flat.subscribe(function (full) {
      let hasChanged = !lastResult;
      domains.forEach(function (domainName, index) {
        const slice = stables[domainName](full);
        if (slice !== lastSlices[index]) {
          lastSlices[index] = slice;
          hasChanged = true;
        }
      });
      if (hasChanged) {
        const result = {};
        for (let sliceIndex = 0; sliceIndex < lastSlices.length; sliceIndex++) {
          Object.assign(result, lastSlices[sliceIndex]);
        }
        lastResult = Object.freeze(result);
      }
      callback(lastResult);
    });
  }

  function domain(names, aliases) {
    const result = {};
    names.forEach(function (name) { if (typeof flat[name] === "function") result[name] = flat[name]; });
    Object.keys(aliases || {}).forEach(function (name) {
      const fn = flat[aliases[name]];
      if (typeof fn === "function") result[name] = fn;
    });
    return result;
  }

  // Computer use controls the desktop's own screen, mouse and keyboard, so it
  // must never be driven from the remote web client (the desktop RPC funnel
  // keeps the commands off the access-policy allowlist as well). The domain
  // still exists with rejecting stubs so shared UI code can feature-detect it.
  function computerUseUnsupported() {
    return Promise.reject(new Error("computer use is not supported on the web client"));
  }
  const computerUseStubs = {};
  ["refreshStatus", "grant", "revoke", "stop", "confirm", "deny", "setEnabled", "setVirtualDisplayPreference", "requestPermissions", "permissionStatus"]
    .forEach(function (name) { computerUseStubs[name] = computerUseUnsupported; });

  window.TauriBridge = {
    available: true,
    lifecycle: { init: flat.init },
    state: { get, getMany, subscribe, subscribeMany },
    platform: {},
    chat: domain(["sendMessage", "sendMessageToSession", "getComposerDraft", "setComposerDraft", "retryFirstTurn", "prefillComposer", "restoreTaskDraft", "reserveUnsentDraft", "releaseUnsentDraft", "retainUnsentDraft", "takeUnsentDraft", "removeQueued", "prioritizeQueued", "editQueued", "cancelGeneration", "cancelShellTask"]),
    auxChat: domain([], {
      ensure: "auxChatEnsure",
      send: "auxChatSend",
      snapshot: "auxChatSnapshot",
      reset: "auxChatReset",
    }),
    voice: domain(["startVoiceInput", "cancelVoiceAsrSetup", "closeVoiceAsrSetup", "cancelVoiceInput", "clearVoiceInput", "abandonVoiceResult", "getVoiceOperationId", "beginVoiceSubmission", "completeVoiceSubmission", "dismissVoiceInput", "hasVoiceSubmissionPending", "appendVoiceText"]),
    knowledge: domain(["mountCollection", "setCollectionEnabled", "removeCollection", "unmountCollection", "listCollections", "kbModelStatus", "cancelKbModel"]),
    scheduled: domain(["loadScheduledTasks", "loadScheduledTaskRecentRuns", "selectScheduledTask", "refreshScheduledTaskData", "dismissScheduledTaskError", "createScheduledTask", "updateScheduledTask", "pauseScheduledTask", "resumeScheduledTask", "deleteScheduledTask", "runScheduledTaskNow", "startScheduledTaskChat", "openScheduledRunChat", "exitScheduledRunChat"]),
    sessions: domain(["createNewSession", "switchToSession", "deleteSession", "renameSession", "toggleSessionPinned", "archiveSession", "restoreArchivedSession", "onSessionDeleted", "getSessionWorkspaceBinding"]),
    monitor: domain(["startMonitorPolling", "stopMonitorPolling", "clearMonitorStats"]),
    settings: domain(["setSelectedPet", "saveSettings", "saveSearchSettings", "listBuiltinFeatures"]),
    feedback: domain(["submitFeedback"]),
    // Vendor-edition vLLM bootstrap is a desktop-only surface (same for appUpdate/webAccessAdmin):
    // the related commands are not in the web access-policy allowlist, the capability bit is always false, and the whole domain is an empty stub on the web.
    vllm: {},
    models: domain(["saveModel", "readLastSuccessfulModelsEvidence", "readModelsReadGeneration", "readPublishedModelsEvidence", "reloadSavedModels", "revealModelApiKey", "deleteModel", "setActiveModel", "loadSessionModel", "switchModel", "testModelConnection", "getImageInputCapability", "testImageInputCapability", "probeEndpointModels", "probeLocalServerKind"]),
    interaction: domain(["toggleSuperPerm", "acceptPlan", "discardPlan", "exitPlanToYolo", "setSessionMode", "setPlanModeNext", "setDraftMode", "setModeLane", "getCodePermissionPrefs", "confirmCodeYolo", "syncModeState", "planStuckReplan", "planStuckGo", "submitUserInput", "cancelUserInput", "summonPinvou", "inspectPinvou", "resolvePinvouReview", "dismissPinvouReview", "editLastTurn"]),
    rendering: domain(["renderMarkdown"]),
    // Remote control (desktop web-proxy management) is a desktop-only surface: an empty stub on the web (capability bit
    // always false, web_access_* commands not in the allowlist).
    remoteControl: {},
    artifacts: domain(["artifactInfo", "readArtifactText", "writeArtifactText", "readArtifactImageB64", "readArtifactThumbnail", "renderArtifactVisual", "openContainingFolder", "revealSessionFolder", "openScheduledTaskFolder", "openArtifactExternal", "downloadArtifact", "listDeliverableIndex", "openUserExternalUrl"]),
    attachments: domain(["addAttachmentByPath", "addPasteImage", "notifyPasteRejected", "removeAttachment", "pickAndAttach", "uploadDeviceFiles", "resolveConversationAttachment", "openConversationAttachment", "revealConversationAttachment"]),
    files: domain([
      "pickFiles",
      "pickFolders",
      "pickManageFolder",
      "pickRebindFolder",
      "pickWorkspaceFolder",
      "pickFeedbackFiles",
    ]),
    personas: domain(["loadPersonas", "getPersonas", "readPersonaBody", "equipPersona", "unequipPersona", "postCardCreatorIntro", "createPersona", "updatePersona", "deletePersona"]),
    memory: domain(["loadMemoryOverview", "saveMemoryProfilePatch", "updateMemoryItem", "deleteMemoryItem", "confirmMemoryCandidate", "ignoreMemoryCandidate", "neverMemoryCandidate", "organizeMemory", "loadOrganizeHistory"]),
    // In-app upgrade is a desktop-only surface (the check/download/install/restart commands are not in the web
    // access-policy allowlist, the appUpdate capability bit is always false): the whole domain is an empty stub on the web.
    updater: {},
    dependencies: domain(["checkDependencies"]),
    computerUse: computerUseStubs
  };
})();
