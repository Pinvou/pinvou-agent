/**
 * tauri-bridge.js — Tauri 后端通信桥
 *
 * 封装所有 invoke/listen，维护前端状态，通过 pub/sub 推给 React。
 * 桌面由原生注入 window.__TAURI__；Web 由 platform/web/bootstrap.js 和独立 web bridge 承担。
 * 缺少原生注入的独立预览仅导出 available:false 和安全渲染器，不提供后端能力。
 */
(function () {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim classic-script artifact; strict mode is part of the payload (round-7 review: a lint-cleanup pass stripped this directive from every classic script it touched; the sessions lane was restored alone)
  "use strict";

let pinvouSharedtauriMainCache = null;
// steered sidecar 钩子与 tauriSessions create（bridge/sessions.js）同形同体：
// 共享 saveWorkingSetTo/loadWorkingSetFrom 经这两个可选钩子挂接（web 不传即跳过），
// tauriMain 的 commitReconciledWorkingSet reconcile 落盘走的就是共享 saveWorkingSetTo。
function pinvouSharedtauriMain() {
  if (!pinvouSharedtauriMainCache) pinvouSharedtauriMainCache = window.PinvouBridgeShared.create("tauriMain", { state, BT_TABLE, PINVOU_SCENE_EVENTS_STORAGE_PREFIX, invoke, startThinking, recordAuthoritySyncDiagnostic, getBuffer, runSyncOnSession, notify, addChatItem, reportSidecarReadFailure, extractArtifactPaths, scheduledRunSessionOwners, sessionStates, isDeliverable, personaPlaceholderTitles, rerenderFromMessages, resetPendingAssistant, mergeHydratedChatItems, restoreSteeredWorkingSet: function (buf) { state.steeredMessages = buf.steeredMessages || []; }, saveSteeredWorkingSet: function (buf) { buf.steeredMessages = state.steeredMessages; }, itemIdSeq: { get value() { return itemIdSeq; }, set value(v) { itemIdSeq = v; } }, toolMeta: { get value() { return toolMeta; }, set value(v) { toolMeta = v; } }, currentStreamId: { get value() { return currentStreamId; }, set value(v) { currentStreamId = v; } }, currentStreamText: { get value() { return currentStreamText; }, set value(v) { currentStreamText = v; } }, pendingAssistantText: { get value() { return pendingAssistantText; }, set value(v) { pendingAssistantText = v; } }, pendingAssistantBlocks: { get value() { return pendingAssistantBlocks; }, set value(v) { pendingAssistantBlocks = v; } } });
  return pinvouSharedtauriMainCache;
}

  // Browser transport owns its own replay and persistence semantics.
  if (window.PinvouPlatform && (window.PinvouPlatform.kind === "web" || window.PinvouPlatform.isWeb === true)) return;

  const TAURI = window.__TAURI__;
  if (!TAURI) {
    console.warn("[TauriBridge] Tauri not available — browser preview mode");
    // 独立预览不经共享核：壳化的 renderMarkdown 依赖 index.html 先载的
    // PinvouBridgeShared，且早退分支之后声明的桥内常量处于 TDZ——本地保底
    // 渲染链（权威渲染器 → 共享 fallback → 内联转义）保持预览自包含且安全。
    function standaloneSafeRenderMarkdown(text) {
      if (window.PinvouMarkdownRenderer && typeof window.PinvouMarkdownRenderer.renderMarkdown === "function") {
        return window.PinvouMarkdownRenderer.renderMarkdown(text);
      }
      if (window.PinvouMarkdownBridgeFallback && typeof window.PinvouMarkdownBridgeFallback.renderMarkdown === "function") {
        return window.PinvouMarkdownBridgeFallback.renderMarkdown(text);
      }
      return String(text == null ? "" : text).replaceAll(/[&<>"']/g, function (c) {
        return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
      });
    }
    window.TauriBridge = {
      available: false,
      lifecycle: { init: function () { return Promise.resolve(); } },
      state: {
        get: function () { return {}; },
        getMany: function () { return {}; },
        subscribe: function () { return function () {}; },
        subscribeMany: function () { return function () {}; },
      },
      rendering: { renderMarkdown: standaloneSafeRenderMarkdown },
    };
    return;
  }

  const invoke = TAURI.core.invoke;
  const { listen } = TAURI.event;
  const dialogOpen = TAURI.dialog?.open;
  function startupMark(stage, detail) {
    if (window.__PINVOU_STARTUP__) window.__PINVOU_STARTUP__.mark(stage, detail);
  }
  function startupNow() {
    return window.performance && typeof window.performance.now === "function"
      ? window.performance.now()
      : Date.now();
  }
  async function startupAwait(stage, action) {
    const started = startupNow();
    startupMark(stage + ":start");
    try {
      const result = await action();
      startupMark(stage + ":done", "duration_ms=" + (startupNow() - started).toFixed(1));
      return result;
    } catch (error) {
      startupMark(stage + ":error", "duration_ms=" + (startupNow() - started).toFixed(1) + " error=" + String(error));
      throw error;
    }
  }
  async function refreshConnectorAuthGates() {
    startupMark("bridge:connector_auth_refresh:start");
    try {
      const result = await invoke("refresh_connector_auth_gates");
      startupMark("bridge:connector_auth_refresh:done", "elapsed_ms=" + result.elapsed_ms);
      return result;
    } catch (error) {
      startupMark("bridge:connector_auth_refresh:error", String(error));
      throw error;
    }
  }

  async function loadPlatformCapabilities() {
    try {
      const detected = await invoke("get_platform_capabilities");
      state.platformCapabilities = Object.assign(
        {},
        state.platformCapabilities,
        detected,
        {
          loaded: true,
        }
      );
    } catch (error) {
      state.platformCapabilities = Object.assign({}, state.platformCapabilities, {
        loaded: false,
      });
      console.warn("[platform] capability detection failed", error);
    }
    notify();
    return state.platformCapabilities;
  }

  async function loadKnowledgeEmbedderAfterFirstFrame() {
    startupMark("bridge:knowledge_embedder_async:start");
    state.kbModelSetup = Object.assign({}, state.kbModelSetup, {
      startupLoading: true,
      startupReady: null,
      error: null,
      // 加载成功即取代既有结局：同步清掉陈旧的「已取消下载」中性提示，
      // 否则先取消后（自动）加载成功的界面会复现早已过期的取消文案。
      cancelled: false,
    });
    notify();
    try {
      const ready = await invoke("kb_model_load_after_first_frame");
      const modelStatus = await invoke("kb_model_status").catch(function () { return null; });
      state.kbModelSetup = Object.assign({}, state.kbModelSetup, {
        startupLoading: false,
        startupReady: !!ready,
        status: modelStatus,
      });
      notify();
      startupMark("bridge:knowledge_embedder_async:done", "ready=" + !!ready);
      if (window.__PINVOU_STARTUP__) window.__PINVOU_STARTUP__.flush();
      return !!ready;
    } catch (error) {
      const failedStatus = await invoke("kb_model_status").catch(function () { return null; });
      state.kbModelSetup = Object.assign({}, state.kbModelSetup, {
        startupLoading: false,
        startupReady: false,
        status: failedStatus,
        error: String(error),
      });
      notify();
      startupMark("bridge:knowledge_embedder_async:error", String(error));
      if (window.__PINVOU_STARTUP__) window.__PINVOU_STARTUP__.flush();
      console.warn("[knowledge] embedding 后台加载失败", error);
      return false;
    }
  }

  // ── Markdown rendering (vendor scripts loaded in index.html) ─────
  // 抹平裸 <script>/<style>/<iframe> 等危险标签:它们一旦被 marked 透传成真 HTML,
  // 浏览器按 HTML 解析时 script 元素会"吞掉"后续兄弟节点直到 </script>(或文档末尾),
  // 然后 DOMPurify 把整段 script 连同被卷进去的内容一起剥掉。后果:LLM 正文里裸写
  // "在同一个 <script> 标签内……"会把后续表格/文字整段吞掉(历史上品悟报告表格踩过)。
  //
  // 关键:在 marked.parse 【之后】做替换,而不是之前。原因:marked 给代码块/inline code 的
  // 输出本身就已经把 < 转义成 &lt;(不会有真 <script>),只有用户在正文里裸写 HTML 时才会
  // 透传出 <script>。post-process 只命中后者,不会双重转义代码块里的 `<script>` 字面量。
  // 优先委托共享渲染器 window.PinvouMarkdownRenderer（npm 版，含语法高亮）；在其尚未安装的
  // 短暂窗口退回 vendor 全局兜底。兜底实现已收敛到 shared/markdown-bridge-fallback.js
  // （随 index.html 以普通脚本加载，暴露 window.PinvouMarkdownBridgeFallback），消除两份逐字复制。
  // 整条 fallback 链（含最末级的 escapeHtml fail-open）都在 shared/bridge-shared-helpers.js
  // 的 renderMarkdown 里；本文件只剩转发 —— 共享基座未加载时这里直接抛错（加载期即暴露），
  // 而不是静默 fail-open（round-9 review：原文注释仍声称 escapeHtml 保留在本文件）。
function renderMarkdown(text) { return pinvouSharedtauriMain().renderMarkdown(text); }



  // The pet is a separate WebView and must not own a second copy of the main
  // application state. Keep only the renderer used by its activity cards and
  // return before chat listeners, session loading, polling, or update checks.
  const locationSearch = String((window.location && window.location.search) || "");
  const isPetWindow = /(?:^|[?&])window=pet(?:&|$)/.test(locationSearch);
  const isDetachedWindow = /(?:^|[?&])detached=1(?:&|$)/.test(locationSearch);
  function detachedQueryValue(name) {
    const query = locationSearch.replace(/^\?/, "").split("&");
    for (let i = 0; i < query.length; i++) {
      const pair = query[i].split("=");
      if (pair[0] !== name) continue;
      try { return decodeURIComponent((pair.slice(1).join("=") || "").replaceAll('+', " ")); }
      catch { return pair.slice(1).join("=") || ""; }
    }
    return "";
  }
  const detachedWindowKind = isDetachedWindow ? (detachedQueryValue("kind") || "monitor") : "";
  const detachedWindowSessionId = isDetachedWindow ? detachedQueryValue("id") : "";
  if (isPetWindow) {
    window.TauriBridge = {
      available: false,
      rendering: { renderMarkdown },
    };
    return;
  }

  function installBridgeFeature(name, context) {
    const registry = window.__PINVOU_TAURI_BRIDGE_FEATURES__;
    const factory = registry && registry[name];
    if (typeof factory !== "function") throw new Error("Tauri bridge feature not loaded: " + name);
    return factory(context);
  }

  // ── State ────────────────────────────────────────────────────────
  const state = {
    sessions: [],
    archivedSessions: [],
    activeSessionId: null,
    // 模型 load_skill 触发的当前技能 id（如 'visual-design'）→ 点亮 composer 技能标；null=无。
    // 内置自动技能（视觉设计）的"正在使用"指示：新一轮用户消息时清、相关时再点亮。
    activeSkill: null,
    // 「新建对话」点击计数:每次 enterDraft() 自增(含已在草稿态的提前返回)。前端 welcomeToolId
    // 复位 effect 挂它 → 即便 activeSessionId 没变(draft→draft)也能重新求值,否则残留的工具欢迎卡
    // 会一直顶掉「你好」欢迎语(该 tool 无 welcomeQueries 时整块空白)。
    draftEpoch: 0,
    // 跨页面预填输入框请求。比如侧边栏「产出物」一级入口点击「续写/新项目」：
    // 只把草稿放进 composer，不自动发送给模型。
    composerPrefill: { id: 0, text: "" },
    // 当前会话未发送的输入草稿。只存内存，随 session working set 切换；
    // 不落盘，避免把敏感的未发送内容带到下次启动。
    composerDraft: "",
    messages: [],      // Anthropic Messages schema
    chatItems: [],     // display items for React
    // DeepSeek Turn 生命周期(user_start / assistant_done)，来自 timing_events.jsonl；
    // 纯展示诊断数据，不进入 messages 或 LLM 上下文。
    turnTimeline: [],
    activeTurnTimelineId: null,
    // 卡牌加持/卸下事件时间线(sidecar, 不进 messages/LLM)。每项 {kind,pos,...}。
    // pos = 事件发生时的 messages 数, rerender 时按 pos 插回原位, 让重载历史不割裂。
    personaEvents: [],
    // Pinvou 召唤检阅时间线(sidecar, 同 personaEvents, 不进 messages/LLM)。每项 {pos, review}。
    pinvouReviews: [],
    // 专业子模式用户消息标签(sidecar, 不进 messages/LLM)。每项 {pos, scene}。
    pinvouSceneEvents: [],
    // mid-turn steer 消息位置标记(sidecar, 不进 messages/LLM)。每项 {pos, text}：
    // steer 落盘与 admission 对齐、无 <turn_meta> 尾块, 重载靠它恢复 steeredMidTurn。
    steeredMessages: [],
    // Pinvou 检阅结果弹窗(不进对话流);null=关闭。一次只一个,裁决/跳过直接操作它的 review、不靠 pos。
    pinvouModal: null,
    // 本 turn 被 write/append/edit 改过的产物 path(去重)。chat:done 时给每个补一张成品卡
    // (present 过的复用 title/desc;没 present 的兜底首卡),turn 内改几次都只一张。
    turnDirtyArtifacts: [],
    // 本 turn 已 present_artifact 出过成品卡的产物 path —— chat:done 兜底补卡时跳过,不重复。
    turnPresentedArtifacts: [],
    busy: false,
    // Sessions with a compaction in flight, { session_id: set-at epoch ms }.
    // chat:compaction start sets it and done/fail/cancel clears it; the main
    // lane's compact entry disables off it (the same mechanism as the code
    // lane's lane.compacting). Outside the working set (not among
    // saveWorkingSetTo's explicit fields), so session swaps don't touch it;
    // session deletion/eviction clears it together with turnUsageDirty.
    compactingSessions: {},
    compactionStarts: {},
    compactionSeq: 0,
    monitor: null,
    backendOnline: null, // null=checking, true, false
    platformCapabilities: {
      loaded: false,
      showSuperPermissionSettings: false,
      usesBundledDependencyInstaller: false,
      taskCompletionNotificationsDefault: true,
      localVllmSupported: false,
      codexAcpSupported: false,
      browserNativeDisplay: false,
      localEmbedSupported: false,
      // Global wake-up shortcut (set_global_shortcut_config); false on Wayland
      // Linux. Fail-closed so the settings toggle stays disabled until
      // load_platform_capabilities corrects the slice.
      globalShortcutsAvailable: false,
      // Semantic selector for the computer-use virtual-display note row
      // ("windows" | "macos" | "linux"). Fail-closed "": no per-platform
      // note renders until load_platform_capabilities answers with the
      // compiled target's selector — the notes are desktop product copy, so
      // the web lane (which never loads the Tauri command) simply keeps "".
      virtualDisplayNote: "",
    },
    settings: null,
    selectedPet: "lingling",
    memory: {
      loading: false,
      error: null,
      profile: null,
      preferences: [],
      work_context: [],
      current_focus: [],
      recent_activity: [],
      pending: [],
      runtime: null,
      snapshot_path: "",
    },
    // 「添加模型」方案:已保存模型列表 + 全局默认 id + 当前会话绑定的模型 id
    savedModels: [],
    modelsLoaded: false,
    activeModelId: null,
    defaultModelRef: null,
    currentSessionModelId: null, // 当前 active session 显式绑定的模型;null=跟随全局默认
    currentSessionModelRef: null,
    superPermEnabled: false,
    // Computer use (screenshot + keyboard/mouse control) authorization state. enabled is
    // the global switch (off by default);
    // granted/stopped/sessionId/grantRequest/confirmRequest describe the current active
    // session's authorization and pending requests, maintained by bridge/computer_use.js.
    computerUse: {
      enabled: false,
      granted: false,
      stopped: false,
      // Whether this OS has a computer_use backend at all (from
      // computer_use_get_status.platform_supported); lets settings disable the
      // toggle instead of letting users enable something that cannot work.
      // Defaults false (fail closed): on an unsupported OS the toggle must
      // not render enabled until the first get_status corrects the slice.
      platformSupported: false,
      // The virtual-display projection defaults (virtualDisplayState/
      // virtualDisplayDetail/preferVirtualDisplay/physicalSessionLive/
      // sessionDisplayTarget/grantedTarget) are seeded by the computer_use
      // feature itself at install time — bridge/computer_use.js is their
      // single source (R13; previously both files carried copies and no
      // test pinned either). Do not restate them here.
      sessionId: null,
      grantRequest: null,
      confirmRequest: null,
    },
    modeState: { mode: "auto" },
    // Per-lane (work/code) global default modes (null = the lane was never
    // explicitly chosen; tri-mode resolution: code/bound→plan, unbound
    // plain→auto — an explicit Auto choice surfaces as "auto" via the
    // backend's *_auto companion flags). Source of truth for the draft-state
    // chip display and switches: fetched at startup via get_mode_defaults,
    // written back on draft switches via set_mode_default.
    modeDefaults: { work: null, code: null },
    // The lane the current chat page is in (work; the code page lane has its
    // own draft-control logic). The lane is a pure frontend concept, passed
    // in explicitly by ChatView with pinvouMode; the bridge never reads
    // localStorage.
    modeLane: "work",
    // 草稿态寄存的多智能体开关意图：不物化会话，首条消息创建会话时落后端。
    pendingDraftMultiAgent: false,
    // Staged explicit mode of a bound-workspace draft (null = never explicitly
    // chosen): bound drafts run in the code lane (code mode's safety posture),
    // applied per session from the staged value at materialization; when
    // unstaged, the backend resolves the code lane global default and the
    // frontend no longer applies the work lane default.
    pendingDraftMode: null,
    // Working directory selected in draft state (plain chat, mirroring the code
    // mode draft selector): null = default (session-private directory). Sent to
    // create_session via the workspacePath parameter, cleared after successful
    // materialization, reset by enterDraft.
    draftWorkspacePath: null,
    // Draft staging for the project channel (§9.3): the keychain snapshot and
    // project ownership, passed down with the materializing create_session;
    // null/empty = a plain-folder or temporary draft.
    draftWorkspaceRoots: [],
    draftProjectId: null,
    // 最新 plan/todos 快照（用于 mode header 进度 chip，与 plan_ready 卡解耦）
    planSnapshot: { plan: null, todos: null },
    // 当前 session 产物列表 [{ path, basename }]
    artifacts: [],
    // 最近一次磁盘产物变更。用于刷新已打开的预览；列表是否变化不能作为唯一信号。
    artifactChange: { seq: 0, path: "", event: "", sessionId: "", at: 0 },
    // 多 session 并发:每个 session 是否正在生成 { session_id: bool }，会话列表显示「工作中」转圈
    sessionBusy: {},
    // 排队式输入:当前 session 生成中时积压的待发消息 [{ id, text, displayText, attachments }]
    queued: [],
    // 输入框待发附件 [{ id, basename, status:'parsing'|'ready'|'error', result, error }]
    attachments: [],
    // Token budget (input_tokens / maxModelLen). max=0 means the window is
    // unknown: the context meter line stays hidden (its render guard needs
    // max > 0) until a real window lands — a chat:usage context_window or a
    // local backend max_model_len. No fabricated denominator.
    tokens: { input: 0, max: 0 },
    // 思考指示器：active 时 React 渲染计时气泡（Braille + 思考中/调用工具 + 秒数）
    thinking: { active: false, phase: "thinking", toolName: "", startedAt: 0 },
    // 卡片池: 专家面具。activePersona = 当前 session 加持的专家卡(完整对象)或 null,
    // 驱动聊天室右上角挂件。
    activePersona: null,
    // 知识库挂载: 当前 session 挂载的知识集 id(number)或 null。仿 activePersona 走 buffer,
    // 仅驻内存(后端也只驻内存),重启回到未挂载。名字由前端用知识集列表解析。
    mountedCollection: null,
    mountedCollections: [],
    mountedRemoteCollections: [],
    mountedCollectionsRevision: 0,
    // personaPool 只放轻量元信息(loadState),1078 张卡放模块级 personaPoolCache,
    // 不进 state/订阅快照，避免每个流式 token 都复制完整卡池。
    personaPool: { loadState: "idle" }, // idle | loading | ready | error
    // 应用内升级: updateInfo = check_for_update 返回值(available=true 才有意义)
    appVersion: null,
    updateInfo: null,
    webAccess: {
      active: false,
      endpoint_id: null,
      url: null,
      qr_data_url: null,
      status: "idle",
      relay_url: "",
      web_client_connected: false,
      host_workspace_authorized: false,
      last_error: null,
      starting: false,
    },
    updateChecking: false,
    updateCheckError: null,   // 手动检查的错误/「已是最新」提示文案
    updateDownloading: false,
    updateProgress: 0,        // 0-100
    updateReady: false,       // 安装完成,等用户点重启
    updateError: null,        // 下载/安装阶段错误(sha256/apt stderr 透传)
    updateCancelling: false,  // 用户点了取消,据此把后端「已取消下载」当正常而非错误
    // 依赖体检(设置页): deps = [{key, installed, apt}], null = 尚未检测
    deps: null,
    depsChecking: false,
    depsInstalling: false,    // 一键安装进行中(brew/apt/winget)
    depsInstallError: null,   // 安装失败原因(stderr 透传/取消/包管理器不可用)
    depsInstallProgress: null, // 安装进度 {package,current,total,detail}(后端 deps:install_progress 事件)
    voiceInput: {
      status: "idle",         // idle | requesting_permission | recording | transcribing | postprocessing | completed | cancelled | failed
      message: "",
      error: null,
      category: null,
      stage: null,
      sessionId: null,
      startedAt: 0,
    },
    // 本地语音识别依赖安装引导（首次点麦克风缺组件时弹框）
    voiceAsrSetup: {
      open: false,        // 弹框是否展示
      status: null,       // voice_asr_status 返回 { engine, ffmpeg, model, ready, missing }
      installing: false,  // 安装中
      cancelling: false,  // 已请求取消，等待后端停止下载
      progress: null,     // { stage:'ffmpeg'|'model'|'cancelling'|'cancelled'|'done', downloaded, total }
      error: null,
    },
    // 知识库 embedding 模型按需下载引导（知识库页未装模型时显 gate）
    kbModelSetup: {
      downloading: false, // 下载/部署中
      startupLoading: false, // 已安装模型在首帧后的后台加载状态
      startupReady: null, // null=未知；true=当前进程可用；false=未安装或加载失败
      status: null,       // kb_model_status 返回 { installed, ready, loading, downloading, ... }
      progress: null,     // kb_model:progress 事件 { stage:'download'|'verify'|'prepare'|'done', downloaded, total, ready }
      error: null,
      cancelled: false,   // 最近一次下载被用户取消（中性态，与 error 互斥）
    },
    scheduledTasks: [],
    selectedScheduledTaskId: null,
    scheduledTaskSelectionGeneration: 0,
    scheduledTaskDetail: null,
    scheduledTaskRuns: [],
    scheduledTaskRecentRuns: [],
    scheduledTaskLoading: false,
    scheduledTaskBusyAction: null,
    scheduledTaskError: null,
    scheduledTaskErrorKind: null,
    scheduledTaskCreationSessionId: null,
    scheduledTaskAutoOpenId: null,
    scheduledRunContext: null,
    // 「通过聊天创建」的引导词:只随该会话首条消息发给模型,永不显示在气泡里。
    scheduledTaskPendingGuide: null,
  };
  let initPromise = null;
  let uiDictionary = null;

  // 卡片池 1078 张卡的前端缓存。只读,通过 getPersonas() 取引用,不走 notify 快照。

  // internal streaming state
  let currentStreamText = "";
  let currentStreamId = 0;
  let pendingAssistantText = "";
  let pendingAssistantBlocks = [];
  let itemIdSeq = 0;
  let toolMeta = {};       // id → { name, args }
  // 上下文行口径保护：TurnComplete 的 usage.input_tokens 是本轮所有请求的累加
  // （计费口径）。只有单请求的"干净轮"该值才等于当前上下文占用；本轮一旦出现
  // 工具调用/重试/压缩（= 多请求），就跳过这次 tokens 更新，保留上一个准确值。
  const turnUsageDirty = {};  // session_id → bool

  function safeConsoleInfo(...args) {
    if (typeof console !== "undefined" && typeof console.info === "function") {
      console.info(...args);
    }
  }
  function recordAuthoritySyncDiagnostic(event, details) {
    try {
      const diagnostics = window.PinvouAuthoritySyncDiagnostics;
      if (diagnostics && typeof diagnostics.record === "function") {
        diagnostics.record(event, details || {});
      }
    } catch { /* no-op by design; see surrounding context */ }
  }
function authoritySyncBufferSnapshot(sid, buf) { return pinvouSharedtauriMain().authoritySyncBufferSnapshot(sid, buf); }

  // ── bridge 层 UI 文案（系统消息/状态标签）──────────────────────
  // bridge 在事件回调里生成文案,拿不到 React 的 t;按 state.settings.language 取词,中文兜底。
  // 发给 LLM 的检阅/计划补充指令也按界面语言取词。
  const BT_TABLE = {
    en: {
      ...(typeof window !== "undefined" && window.PinvouMemoryRefusal ? window.PinvouMemoryRefusal.copy.en : {}),
      newChatFailed: "⚠️ Failed to create chat: ", loadChatFailed: "⚠️ Failed to load chat: ", deleteFailed: "⚠️ Delete failed: ",
      personaUnequipped: "🎴 Expert card removed: ",
      reviewFixHeader: "Apply the review notes below — **revise only the targeted sections, do not rewrite the whole document**:",
      reviewVerifyHeader: "The items below involve external facts — **verify first, cite your sources, and don't edit from memory**:",
      reviewAdoptHeader: "The following decisions are final — update the artifacts accordingly:",
      reviewAskHeader: "For the pending items below, ask me formally via request_user_input instead of guessing:",
      reviewFillHeader: "The artifact is still missing the dimensions below — add them (keep everything else; add only, don't rewrite):",
      reviewFillFooter: "(For anything involving external facts, verify before writing and cite sources — don't fabricate from memory.)",
      planStuckReplanPrompt: "Use the todo_write tool to lay out the full plan steps — don't call write tools directly.",
      planStuckGoPrompt: "Continue the task per the plan discussed above — write files / run commands directly; no more plan discussion.",
      planHistorical: "📜 Past plan", planSuperseded: "📜 Superseded by a newer plan",
      attachStillParsing: "⚠️ Attachment still parsing, try again shortly",
      imageUnsupported: "The current model does not support images. Switch to an image-capable model, or configure a vision model in model settings.",
      imageUnknown: "Image input capability of the current model is unknown. If it supports images, set image input to “Supports images” in model settings; you can also configure a vision model.",
      sessionModelStale: id => `The model selected for this conversation is no longer available (missing saved model: ${id}). Please pick a model again in this conversation.`,
      modelSelectionRequired: "No model is selected yet. Pick a model in model settings before sending.",
      turnAlreadyInProgress: "⚠️ This chat is already processing a turn. The duplicate send was not executed.",
      steerDropped: "Queued message was not delivered (turn interrupted); your text was restored to the input",
      steerFailedTimedOut: "Interrupt failed (engine did not answer in time); your text was restored to the input",
      steerFailedQueuedTimedOut: "Interrupt failed (engine did not answer in time); the message stayed queued and will be sent in order",
      steerFailedQueuedUnconfirmed: "Interrupt failed (delivery could not be confirmed); the message stays queued but will not be sent automatically — check the transcript before sending it again",
      steerDroppedQueued: "Queued message was not delivered (turn interrupted); it stayed queued and will be sent in order",
      steerFailedLost: "Interrupt failed (turn interrupted); the message was not delivered and could not be restored — send it again",
      steerFailedQueued: "Interrupt failed (session unavailable or engine not running); the message stayed queued and will be sent in order",
      steerDroppedDuringEdit: "The edit could not be applied (turn interrupted); the queued message stayed unchanged and will be sent in order",
      steerEditRestored: "The edit could not be applied (turn interrupted); the original message was not delivered and its text was restored to the input — retry the edit",
      steerFailedUnconfirmed: "Interrupt failed (delivery could not be confirmed); the queued message was not re-queued — check the transcript before sending it again",
      steerFailed: "Interrupt failed (session unavailable or engine not running); your text was restored to the input",
      interruptQueuedFailed: "Interrupt & send failed; the message was restored to the queue",
      interruptBusy: "Another interrupt is already in progress; the message stays queued — retry in a moment",
      compactStart: "⏳ Compacting context", compactDone: "✓ Context compacted", compactFail: "⚠️ Compaction failed", compactInactive: "session engine is not running", compactCancel: "Context compaction canceled", compactAuto: " (auto)",
      toolGateDecision: "Permission gate", toolGateAllowed: "allowed", toolGateDenied: "denied", toolGateUnavailable: "could not review and denied", toolGateAgent: "agent", toolGateRisk: "risk",
      toolGuardrailDenied: "Guardrail denied", toolGuardrailDeniedSessionDenied: "this exact operation was denied in this session (a changed request asks again)", toolGuardrailDeniedPlan: "Plan mode is read-only; denied", toolGuardrailDeniedAskOff: "ask-on-guardrail is off; denied outright",
      approvalDecisionFailed: "⚠️ decide_approval failed: ",
      compactPruneMerged: "Auto-compaction: tool-result cleanup, messages unchanged",
      gpuUnavailable: "GPU info unavailable",
      betaVersionSuffix: "",
      superOn: "⚠️ Super permission enabled", superOff: "Super permission disabled",
      approved: "✅ Approved", echoGo: "✅ Do it",
      acceptPlanFailed: "⚠️ accept_plan failed: ",
      planDiscarded: "🚪 Plan discarded", discardPlanFailed: "⚠️ discard_plan failed: ", exitPlanFailed: "⚠️ Failed to exit Plan: ", switchModeFailed: "⚠️ Failed to switch mode: ", planContinueFailed: "⚠️ Failed to send continue instruction: ", modePersistFailed: "⚠️ Mode applied but NOT saved — a restart keeps whatever part was saved: ",modeAskPersistFailed: "The switch is effective, but the ask-on-guardrail setting failed to save: ", modeSyncFailedEffective: "The switch is effective, but the live engine sync failed; toggle the mode again to repair it: ", editResendSyncPending: "The last mode switch failed its live engine sync, so the edit resend is not accepted — toggle the mode again and retry", 
      replanRequested: "📋 Asking the AI to re-plan…",
      openFailed: "⚠️ Open failed: ", pasteImageFailed: "⚠️ Paste image failed: ",
      filePickUnavailable: "⚠️ File picker unavailable", filePickFailed: "⚠️ File selection failed: ",
      equipFailed: "⚠️ Equip failed: ",
      shellOutputOmitted: kind => `[Earlier ${kind} output omitted]`, shellUnknownExit: "unknown",
      shellTaskFinished: code => `[Task finished, exit code: ${code}]`,
      skillContentHidden: "(Skill loaded, content hidden)",
      desktopDoneSyncPending: "⚠️ The conversation finished on desktop, but the authoritative record has not synced yet; you can retry once reconnected.",
      sessionSyncingTurn: "This chat is still syncing a turn completed elsewhere. Please try again shortly.",
      targetSessionMissing: "Target chat does not exist",
      replyContentEmpty: "Reply content is empty",
      targetSessionSyncing: "The target chat is still syncing a turn completed elsewhere",
      summonNeedsSession: "Start a conversation first, then summon Pinvou to review.",
      runHasNoSession: "This run has no chat to open",
      sessionDataInvalid: "Chat data is invalid",
      voicePermissionDenied: "Microphone permission was denied. Allow this app to access the microphone in system settings, then try again.",
      voiceNoDevice: "No available microphone detected. Check that the recording device is enabled and not in use by another app.",
      voiceConstraintUnsupported: "Could not start recording: the current microphone or WebView does not support the required recording configuration. Try again; if it still fails, check the microphone settings or update system components.",
      voiceEmptyResult: "No speech was recognized. Move closer to the microphone and try again.",
      voiceContextMismatch: "Recognition finished, but the chat had already switched, so the result was not inserted.",
      voiceTimeout: "Voice input timed out. Please try again.",
      voiceRecognitionFailed: "Speech recognition failed. Please try again later.",
      voiceInputFailed: "Voice input failed. Check the microphone and try again.",
      voiceCancelled: "Voice input cancelled",
      voiceDeviceTimeout: "Microphone detection timed out; no recording device found. Check the device connection and the system microphone settings, then try again.",
      voiceTranscribing: "Transcribing…",
      voicePostprocessing: "Polishing voice text…",
      voiceTaskPostprocessing: "Rewriting voice task…",
      voiceEditPostprocessing: "Editing current input…",
      voiceRecordingTooShort: "Recording is too short. Please try again.",
      voiceRecordingTooLong: "Recording is too long. Please shorten it and try again.",
      voiceAudioInvalid: "The recorded audio is invalid. Please record again.",
      voiceMicUnavailable: "The microphone is in use by another app. Close it or pick another microphone, then try again.",
      voiceMicBusyOtherWindow: "Voice input is already recording in another app window. Stop it there, then try again.",
      voiceMicOwnershipUnavailable: "Recording ownership could not be verified (start failed closed). Please try again.",
      voiceWrittenBack: "Transcribed text inserted into the input box",
      voiceTaskSent: "Voice task sent",
      voiceEditPreviewReady: "Voice edit ready to review",
      voiceEditNoChange: "Voice edit made no changes; original text kept",
      voiceEditPostprocessFailed: "Voice edit processing failed; your input was not changed. Please try again.",
      voiceEditPostprocessDisabled: "Smart organize is off, so voice edit is unavailable; your input was not changed. Enable smart organize in Settings to use voice edit.",
      voiceCheckingDevice: "Checking microphone…",
      voiceRequestingPermission: "Requesting microphone permission…",
      voiceWebviewNoMic: "This WebView does not support microphone capture.",
      voiceWebviewNoRecording: "This WebView does not support audio recording.",
      voiceNoDeviceConnect: "No available microphone detected. Connect or enable a recording device, then try again.",
      voiceRecording: "Recording… tap again to finish",
      voicePermissionDeniedRetry: "Microphone permission was denied. Tap voice input again and choose Allow in the prompt; if it still fails, check the system microphone settings.",
      scheduledCreateFailed: "Failed to create scheduled task: ",
      scheduledTaskFallbackName: "Scheduled task",
      scheduledActionBusy: "Another scheduled task operation is still in progress",
      scheduledCreateNoId: "Failed to create scheduled task: backend returned no task ID",
      scheduledChatPrefill: "I want to create a scheduled task: ",
      pickFolderTitle: "Choose a working directory",
      fileMediaFilterName: "Images and videos",
      kbPickFolderTitle: "Choose folders to import into the knowledge base",
      rebindPickFolderTitle: "Choose the folder to rebind this project to",
      manageAddFolderTitle: "Choose a folder to add to the project",
      workspacePickFolderTitle: "Choose a workspace folder",
      memoryWriteFailed: "Memory write failed: ", memoryIgnoreFailed: "Failed to ignore memory: ", memoryNeverFailed: "Failed to set \"never ask\": ",
      attachEmptyFile: "Empty files cannot be added", attachAddCancelled: "Attachment add canceled", attachInvalidResult: "Attachment add returned no valid result", deviceUploadFailed: "⚠️ Upload failed: ",
      planTicketInvalid: "⚠️ The plan credential is no longer valid. Regenerate the plan before executing.",
      remoteTurnSyncing: "⚠️ This chat is still syncing a turn finished on another device. Try again shortly.",
      mountCollectionFailed: "Failed to mount collection: ",
      metricUnavailable: "Not provided",
      depsInstallManual: "The missing items cannot be installed in one click. Install them as described in the notes above each missing item, then re-check.",
      remoteCmdNotAllowed: cmd => "Remote control does not allow this command: " + cmd,
      remoteDialogDesktop: "Remote control uses the desktop file picker",
      echoOtherPrefix: "(Other) ",
      newChatFallbackTitle: "New chat",
    },
    ja: {
      ...(typeof window !== "undefined" && window.PinvouMemoryRefusal ? window.PinvouMemoryRefusal.copy.ja : {}),
      newChatFailed: "⚠️ 新規チャットの作成に失敗: ", loadChatFailed: "⚠️ チャットの読み込みに失敗: ", deleteFailed: "⚠️ 削除に失敗: ",
      personaUnequipped: "🎴 エキスパートカードを外しました: ",
      reviewFixHeader: "下のレビュー意見に従い、**該当するセクションのみを修正してください。全文の書き直しはしないでください**：",
      reviewVerifyHeader: "以下の項目は外部事実に関わります。**必ず検証してから修正し、根拠を示してください（記憶に頼った編集はしないでください）**：",
      reviewAdoptHeader: "以下の事項は確定しました。この通り成果物を更新してください：",
      reviewAskHeader: "以下の未確定項目については、推測せず request_user_input で正式に私に質問してください：",
      reviewFillHeader: "成果物には以下の観点が不足しています。補足してください（既存部分は保持し、追記のみで書き換えないでください）：",
      reviewFillFooter: "（外部事実に関わる部分は、検証してから記述し、根拠を示してください。記憶からの創作はしないでください。）",
      planStuckReplanPrompt: "todo_write ツールで計画の全ステップを出力してください。書き込み系ツールを直接実行しないでください。",
      planStuckGoPrompt: "上で議論した計画に従ってタスクを続行してください。ファイルの書き込みやコマンドの実行を直接行い、計画の再議論はしないでください。",
      planHistorical: "📜 過去のプラン", planSuperseded: "📜 新しいプランで上書きされました",
      attachStillParsing: "⚠️ 添付ファイルを解析中です。少し待ってから送信してください",
      imageUnsupported: "現在のモデルは画像に対応していません。画像対応モデルに切り替えるか、モデル設定でビジョンモデルを構成してください。",
      imageUnknown: "現在のモデルの画像入力能力は不明です。画像に対応している場合は、モデル設定で画像入力能力を「画像対応」に設定してください。ビジョンモデルを構成することもできます。",
      sessionModelStale: id => `この会話で選択したモデルの設定は無効になりました（見つからない設定: ${id}）。会話でモデルを選び直してください。`,
      modelSelectionRequired: "モデルがまだ選択されていません。送信する前にモデル設定でモデルを選んでください。",
      turnAlreadyInProgress: "⚠️ このチャットでは別のターンを処理中です。重複した送信は実行されませんでした。",
      steerDropped: "キューしたメッセージが未達（ターン中断）のため、内容は入力欄に復元しました",
      steerFailedTimedOut: "割り込みに失敗しました（エンジンが時間内に応答しませんでした）。内容は入力欄に復元しました",
      steerFailedQueuedTimedOut: "割り込みに失敗しました（エンジンが時間内に応答しませんでした）。内容はキューに残り、順に送信されます",
      steerFailedQueuedUnconfirmed: "割り込みに失敗しました（配信結果を確認できません）。内容はキューに残りますが、自動では送信されません。履歴を確認してから再送してください",
      steerDroppedQueued: "キューしたメッセージが未達（ターン中断）のため、キューに残り、順に送信されます",
      steerFailedLost: "割り込みに失敗しました（ターン中断）。メッセージは未達のまま復元できません。もう一度送信してください",
      steerFailedQueued: "割り込みに失敗しました（セッション無効またはエンジン未起動）。内容はキューに残り、順に送信されます",
      steerDroppedDuringEdit: "編集は適用できませんでした（ターン中断）。キューしたメッセージは変更されず、順に送信されます",
      steerEditRestored: "編集は適用できませんでした（ターン中断）。元のメッセージは未達のため、内容を入力欄に復元しました。編集をやり直してください",
      steerFailedUnconfirmed: "割り込みに失敗しました（配信結果を確認できません）。キューのメッセージは元に戻していません。履歴を確認してから再送を判断してください",
      steerFailed: "割り込みに失敗しました（セッション無効またはエンジン未起動）。内容は入力欄に復元しました",
      interruptQueuedFailed: "割り込み送信に失敗しました。メッセージはキューに復元しました",
      interruptBusy: "別の割り込みが進行中のため実行できません。メッセージはキューに残ります。しばらくしてから再試行してください",
      compactStart: "⏳ コンテキストを圧縮中", compactDone: "✓ コンテキスト圧縮完了", compactFail: "⚠️ 圧縮に失敗", compactInactive: "セッションエンジンが起動していません", compactCancel: "コンテキストの圧縮をキャンセルしました", compactAuto: "（自動）",
      toolGateDecision: "権限ゲート", toolGateAllowed: "許可", toolGateDenied: "拒否", toolGateUnavailable: "レビュー不能のため拒否", toolGateAgent: "エージェント", toolGateRisk: "リスク",
      toolGuardrailDenied: "ガードレール拒否", toolGuardrailDeniedSessionDenied: "このセッションで拒否済みの操作です（内容が変われば再度確認）", toolGuardrailDeniedPlan: "Plan モードは読み取り専用のため拒否", toolGuardrailDeniedAskOff: "ガードレール確認がオフのため直接拒否",
      approvalDecisionFailed: "⚠️ decide_approval に失敗: ",
      compactPruneMerged: "自動圧縮: ツール結果を整理、メッセージ数は不変",
      gpuUnavailable: "GPU 情報を取得できません",
      betaVersionSuffix: "",
      superOn: "⚠️ スーパー権限が有効になりました", superOff: "スーパー権限が無効になりました",
      approved: "✅ 承認済み", echoGo: "✅ これでいく",
      acceptPlanFailed: "⚠️ accept_plan に失敗: ",
      planDiscarded: "🚪 プランを破棄", discardPlanFailed: "⚠️ discard_plan に失敗: ", exitPlanFailed: "⚠️ Plan の終了に失敗: ", switchModeFailed: "⚠️ モード切替に失敗: ", planContinueFailed: "⚠️ 継続指示の送信に失敗: ", modePersistFailed: "⚠️ モードは反映されましたが未保存です——再起動後は保存できた部分が維持されます: ",modeAskPersistFailed: "モードは有効になりましたが、「ガードレール命中時に確認」の設定の保存に失敗しました: ", modeSyncFailedEffective: "モードは有効になりましたが、エンジンとの即時同期に失敗しました。再度切り替えると修復できます: ", editResendSyncPending: "前回のモード切り替えでエンジンとの同期に失敗したため、編集の再送は受理されません。もう一度モードを切り替えてから再試行してください", 
      replanRequested: "📋 AI にプランを出し直させています…",
      openFailed: "⚠️ 開けませんでした: ", pasteImageFailed: "⚠️ 画像の貼り付けに失敗: ",
      filePickUnavailable: "⚠️ ファイル選択を利用できません", filePickFailed: "⚠️ ファイル選択に失敗: ",
      equipFailed: "⚠️ 装備に失敗: ",
      shellOutputOmitted: kind => `[途中の${kind === "stderr" ? "標準エラー" : "標準出力"}を省略]`, shellUnknownExit: "不明",
      shellTaskFinished: code => `[タスク終了、終了コード: ${code}]`,
      skillContentHidden: "（スキルを読み込みました。内容は非表示です）",
      desktopDoneSyncPending: "⚠️ 会話はデスクトップ側で完了しましたが、権威レコードはまだ同期されていません。接続回復後に再試行できます。",
      sessionSyncingTurn: "このチャットは別端末で完了したターンを同期中です。しばらくしてから再試行してください",
      targetSessionMissing: "対象のチャットが存在しません",
      replyContentEmpty: "返信内容が空です",
      targetSessionSyncing: "対象のチャットは別端末で完了したターンをまだ同期中です",
      summonNeedsSession: "先に会話を始めてから Pinvou レビューを召喚してください。",
      runHasNoSession: "この実行記録には開けるセッションがありません",
      sessionDataInvalid: "セッションデータが無効です",
      voicePermissionDenied: "マイクへのアクセスが拒否されました。システム設定でこのアプリのマイクアクセスを許可してから再試行してください。",
      voiceNoDevice: "利用可能なマイクが見つかりません。録音デバイスが有効か、他で使用されていないか確認してください。",
      voiceConstraintUnsupported: "録音を開始できません：現在のマイクまたは WebView が必要な録音設定に対応していません。再試行し、それでも失敗する場合はマイク設定やシステムコンポーネントを確認・更新してください。",
      voiceEmptyResult: "音声を認識できませんでした。マイクに近づいて再試行してください。",
      voiceContextMismatch: "認識は完了しましたが、セッションが切り替わったため結果は自動入力されませんでした。",
      voiceTimeout: "音声入力がタイムアウトしました。再試行してください。",
      voiceRecognitionFailed: "音声認識に失敗しました。しばらくしてから再試行してください。",
      voiceInputFailed: "音声入力に失敗しました。マイクを確認して再試行してください。",
      voiceCancelled: "音声入力をキャンセルしました",
      voiceDeviceTimeout: "マイク検出がタイムアウトし、録音デバイスが見つかりませんでした。デバイスの接続とシステムのマイク設定を確認して再試行してください。",
      voiceTranscribing: "音声を認識中…",
      voicePostprocessing: "音声テキストを整えています…",
      voiceTaskPostprocessing: "音声タスクを整理しています…",
      voiceEditPostprocessing: "現在の入力を編集しています…",
      voiceRecordingTooShort: "録音時間が短すぎます。再試行してください。",
      voiceRecordingTooLong: "録音が長すぎます。短くして再試行してください。",
      voiceAudioInvalid: "録音データが無効です。もう一度録音してください。",
      voiceMicUnavailable: "マイクは他のアプリで使用中です。使用中のアプリを終了するか、別のマイクを選んでから再試行してください。",
      voiceMicBusyOtherWindow: "別のアプリウィンドウで音声入力が進行中です。そちらを停止してから再試行してください。",
      voiceMicOwnershipUnavailable: "録音の所有権を確認できなかったため、開始を中止しました。もう一度お試しください。",
      voiceWrittenBack: "音声を入力ボックスに書き込みました",
      voiceTaskSent: "音声タスクを送信しました",
      voiceEditPreviewReady: "音声編集を確認してください",
      voiceEditNoChange: "音声編集による変更はありません。原文を保持しました",
      voiceEditPostprocessFailed: "音声編集の処理に失敗しました。入力は変更されていません。再試行してください。",
      voiceEditPostprocessDisabled: "スマート整理がオフのため音声編集は利用できません。入力は変更されていません。設定でスマート整理を有効にすると利用できます。",
      voiceCheckingDevice: "マイクデバイスを確認中…",
      voiceRequestingPermission: "マイクの権限をリクエスト中…",
      voiceWebviewNoMic: "この WebView はマイク入力に対応していません。",
      voiceWebviewNoRecording: "この WebView は音声録音に対応していません。",
      voiceNoDeviceConnect: "利用可能なマイクが見つかりません。録音デバイスを接続または有効にして再試行してください。",
      voiceRecording: "録音中です。もう一度タップすると終了します",
      voicePermissionDeniedRetry: "マイクの権限が拒否されています。もう一度音声入力をタップし、許可を選択してください。それでも失敗する場合はシステムのマイク設定を確認してください。",
      scheduledCreateFailed: "スケジュールタスクの作成に失敗：",
      scheduledTaskFallbackName: "スケジュールタスク",
      scheduledActionBusy: "別のスケジュールタスク操作がまだ実行中です",
      scheduledCreateNoId: "スケジュールタスクの作成に失敗：バックエンドがタスク ID を返しませんでした",
      scheduledChatPrefill: "スケジュールタスクを作成したい：",
      pickFolderTitle: "作業ディレクトリを選択",
      fileMediaFilterName: "画像と動画",
      kbPickFolderTitle: "知識ベースにインポートするフォルダーを選択",
      rebindPickFolderTitle: "このプロジェクトの再バインド先フォルダーを選択",
      manageAddFolderTitle: "プロジェクトに追加するフォルダーを選択",
      workspacePickFolderTitle: "ワークスペースフォルダーを選択",
      memoryWriteFailed: "メモリの書き込みに失敗: ", memoryIgnoreFailed: "メモリの無視に失敗: ", memoryNeverFailed: "「今後表示しない」の設定に失敗: ",
      attachEmptyFile: "空のファイルは追加できません", attachAddCancelled: "添付ファイルの追加はキャンセルされました", attachInvalidResult: "添付ファイルの追加で有効な結果が返されませんでした", deviceUploadFailed: "⚠️ アップロードに失敗: ",
      planTicketInvalid: "⚠️ プランの資格情報が無効になりました。プランを再生成してから実行してください。",
      remoteTurnSyncing: "⚠️ このセッションは別の端末で完了したターンを同期中です。しばらくしてから再試行してください。",
      mountCollectionFailed: "ナレッジセットのマウントに失敗: ",
      metricUnavailable: "未提供",
      depsInstallManual: "不足している項目はワンクリックでインストールできません。各不足項目の上にある説明に従ってインストールしてから、再検出してください。",
      remoteCmdNotAllowed: cmd => "リモートコントロールではこのコマンドを呼び出せません: " + cmd,
      remoteDialogDesktop: "リモートコントロールではデスクトップ側のファイル選択ダイアログを使用します",
      echoOtherPrefix: "(その他) ",
      newChatFallbackTitle: "新しいチャット",
    },
    zh: {
      ...(typeof window !== "undefined" && window.PinvouMemoryRefusal ? window.PinvouMemoryRefusal.copy.zh : {}),
      newChatFailed: "⚠️ 新建对话失败: ", loadChatFailed: "⚠️ 加载对话失败: ", deleteFailed: "⚠️ 删除失败: ",
      personaUnequipped: "🎴 已卸下专家卡牌: ",
      reviewFixHeader: "请按下面的检阅意见，**只定向修改对应段落，不要全文重写**：",
      reviewVerifyHeader: "以下几条涉及外部事实，**先查证再改、标明依据，别凭记忆直接改**：",
      reviewAdoptHeader: "以下事项我已拍板，按此更新产物：",
      reviewAskHeader: "以下待定项请用 request_user_input 正式问我，别自己猜：",
      reviewFillHeader: "以下维度产物还缺，请补充进去（保留其余、只增不改）：",
      reviewFillFooter: "（涉及外部事实的，先查证再写、标依据，别凭记忆编。）",
      planStuckReplanPrompt: "请用 todo_write 工具输出完整方案步骤,不要直接调写工具。",
      planStuckGoPrompt: "按上面讨论的方案继续执行任务,直接写文件/跑命令,不要再讨论方案。",
      planHistorical: "📜 历史方案", planSuperseded: "📜 已被新方案覆盖",
      attachStillParsing: "⚠️ 附件还在解析,请稍后再发",
      imageUnsupported: "当前模型不支持图片。请切换到支持图片的模型，或在模型设置中配置视觉模型。",
      imageUnknown: "当前模型的图片输入能力未知。如果它支持图片，请在模型设置中将图片输入能力设为“支持图片”后重试；也可以配置视觉模型。",
      sessionModelStale: id => `当前会话选择的模型配置已失效（缺失配置：${id}），请在对话中重新选择模型。`,
      modelSelectionRequired: "尚未选择模型。请先在模型设置中选择模型后再发送。",
      turnAlreadyInProgress: "⚠️ 当前会话已有一轮正在处理，本次重复发送未执行。",
      steerDropped: "排队消息未送达（回合中断），内容已恢复到输入框",
      steerFailedTimedOut: "插队失败（引擎未及时响应），内容已恢复到输入框",
      steerFailedQueuedTimedOut: "插队失败（引擎未及时响应），内容保留在队列中，将按顺序发送",
      steerFailedQueuedUnconfirmed: "插队失败（送达结果未能确认），内容保留在队列中但不会自动发送；请查看会话记录后再决定是否重发",
      steerDroppedQueued: "排队消息未送达（回合中断），已保留在队列中，将按顺序发送",
      steerFailedLost: "插队失败（回合中断），消息未送达且无法恢复；请重新发送",
      steerFailedQueued: "插队失败（会话不可用或引擎未运行），内容保留在队列中，将按顺序发送",
      steerDroppedDuringEdit: "编辑未能应用（回合中断），排队消息保持不变，将按顺序发送",
      steerEditRestored: "编辑未能应用（回合中断），原消息未送达，内容已恢复到输入框；请重新编辑",
      steerFailedUnconfirmed: "插队失败（送达结果未能确认），队列消息未重新排队；请查看会话记录后再决定是否重发",
      steerFailed: "插队失败（会话不可用或引擎未运行），内容已恢复到输入框",
      interruptQueuedFailed: "插队发送失败，消息已恢复到排队区",
      interruptBusy: "已有打断正在进行，消息保留在排队区，请稍后重试",
      compactStart: "⏳ 正在压缩上下文", compactDone: "✓ 上下文压缩完成", compactFail: "⚠️ 压缩失败", compactInactive: "会话引擎未在运行", compactCancel: "已取消上下文压缩", compactAuto: "（自动）",
      toolGateDecision: "权限闸门", toolGateAllowed: "允许", toolGateDenied: "拒绝", toolGateUnavailable: "无法审查并拒绝", toolGateAgent: "子智能体", toolGateRisk: "风险",
      toolGuardrailDenied: "守卫拦截", toolGuardrailDeniedSessionDenied: "该会话已拒绝此操作（换参数需重新请批）", toolGuardrailDeniedPlan: "Plan 模式为只读，已拒绝", toolGuardrailDeniedAskOff: "守卫询问已关闭，已直接拒绝",
      approvalDecisionFailed: "⚠️ decide_approval 失败: ",
      compactPruneMerged: "自动压缩：已整理工具结果，消息数不变",
      gpuUnavailable: "GPU 信息不可用",
      betaVersionSuffix: "",
      superOn: "⚠️ 超级权限已开启", superOff: "超级权限已关闭",
      approved: "✅ 已批准", echoGo: "✅ 就这么干",
      acceptPlanFailed: "⚠️ accept_plan 失败: ",
      planDiscarded: "🚪 已放弃此方案", discardPlanFailed: "⚠️ discard_plan 失败: ", exitPlanFailed: "⚠️ 退出 Plan 失败: ", switchModeFailed: "⚠️ 切换模式失败: ", planContinueFailed: "⚠️ 发送继续执行指令失败: ", modePersistFailed: "⚠️ 模式已生效但未保存——重启后以已保存的部分为准： ",modeAskPersistFailed: "模式已生效，但 ask-on-guardrail 设置未保存： ", modeSyncFailedEffective: "模式已生效，但引擎实时同步失败；重新切换一次可修复： ", editResendSyncPending: "上一次模式切换与引擎实时同步失败，编辑重发暂不受理——请重新切换一次模式后再试", 
      replanRequested: "📋 让 AI 重出方案…",
      openFailed: "⚠️ 打开失败: ", pasteImageFailed: "⚠️ 粘贴图片失败: ",
      filePickUnavailable: "⚠️ 文件选择不可用", filePickFailed: "⚠️ 选择文件失败: ",
      equipFailed: "⚠️ 加持失败: ",
      shellOutputOmitted: kind => `[中间${kind === "stderr" ? "错误" : "标准"}输出已省略]`, shellUnknownExit: "未知",
      shellTaskFinished: code => `[任务已结束，退出码: ${code}]`,
      skillContentHidden: "（技能已加载，内容不展示）",
      desktopDoneSyncPending: "⚠️ 对话已在桌面端完成，但权威记录暂未同步；恢复连接后可重试。",
      sessionSyncingTurn: "该会话正在同步另一端完成的回合，请稍后重试",
      targetSessionMissing: "目标会话不存在",
      replyContentEmpty: "回复内容为空",
      targetSessionSyncing: "目标会话仍在同步另一端完成的回合",
      summonNeedsSession: "先开始一个对话,再召唤 Pinvou 检阅。",
      runHasNoSession: "该运行记录没有可打开的会话",
      sessionDataInvalid: "会话数据无效",
      voicePermissionDenied: "麦克风权限被拒绝，请在系统设置中允许本应用访问麦克风后重试。",
      voiceNoDevice: "未检测到可用麦克风，请检查录音设备是否启用或被占用。",
      voiceConstraintUnsupported: "无法启动录音：当前麦克风或 WebView 不支持所需的录音配置。请重试；若仍失败，请检查麦克风设置或更新系统组件。",
      voiceEmptyResult: "未识别到语音内容，请靠近麦克风后重试。",
      voiceContextMismatch: "识别已完成，但当前会话已切换，结果未自动写入。",
      voiceTimeout: "本次语音输入超时，请重试。",
      voiceRecognitionFailed: "语音识别失败，请稍后重试。",
      voiceInputFailed: "语音输入失败，请检查麦克风后重试。",
      voiceCancelled: "已取消语音输入",
      voiceDeviceTimeout: "麦克风检测超时，未发现可用录音设备。请检查设备连接和系统麦克风设置后重试。",
      voiceTranscribing: "正在识别语音…",
      voicePostprocessing: "正在整理语音文本…",
      voiceTaskPostprocessing: "正在整理语音任务…",
      voiceEditPostprocessing: "正在编辑当前输入…",
      voiceRecordingTooShort: "录音时间过短，请重试。",
      voiceRecordingTooLong: "录音过长，请缩短后重试。",
      voiceAudioInvalid: "录音数据无效，请重新录制。",
      voiceMicUnavailable: "麦克风被其他应用占用，请关闭占用它的应用或更换麦克风后重试。",
      voiceMicBusyOtherWindow: "另一个应用窗口正在进行语音输入，请先在那里停止后再试。",
      voiceMicOwnershipUnavailable: "无法确认录音所有权，为避免冲突已停止本次启动，请重试。",
      voiceWrittenBack: "语音已写入输入框",
      voiceTaskSent: "语音任务已发送",
      voiceEditPreviewReady: "语音编辑待确认",
      voiceEditNoChange: "语音编辑无变化，已保留原文",
      voiceEditPostprocessFailed: "语音编辑整理失败，当前输入未修改，请重试。",
      voiceEditPostprocessDisabled: "智能整理已关闭，语音编辑不可用；当前输入未修改。可在设置中开启智能整理后使用语音编辑。",
      voiceCheckingDevice: "正在检测麦克风设备…",
      voiceRequestingPermission: "正在请求麦克风权限…",
      voiceWebviewNoMic: "当前 WebView 不支持麦克风采集。",
      voiceWebviewNoRecording: "当前 WebView 不支持音频录制。",
      voiceNoDeviceConnect: "未检测到可用麦克风，请连接或启用录音设备后重试。",
      voiceRecording: "正在录音，再点一次结束",
      voicePermissionDeniedRetry: "麦克风权限已被拒绝，请再次点击语音输入并在授权提示中选择允许；若仍失败，请检查系统麦克风设置。",
      scheduledCreateFailed: "定时任务创建失败：",
      scheduledTaskFallbackName: "定时任务",
      scheduledActionBusy: "另一个定时任务操作仍在进行中",
      scheduledCreateNoId: "创建定时任务失败：后端未返回任务 ID",
      scheduledChatPrefill: "我想创建一个定时任务：",
      pickFolderTitle: "选择工作目录",
      fileMediaFilterName: "图片和视频",
      kbPickFolderTitle: "选择要导入知识库的文件夹",
      rebindPickFolderTitle: "选择重绑定项目的新文件夹",
      manageAddFolderTitle: "选择要添加到项目的文件夹",
      workspacePickFolderTitle: "选择工作区文件夹",
      memoryWriteFailed: "记忆写入失败：", memoryIgnoreFailed: "忽略记忆失败：", memoryNeverFailed: "设置不再提示失败：",
      attachEmptyFile: "空文件无法添加", attachAddCancelled: "附件添加已取消", attachInvalidResult: "附件添加未返回有效结果", deviceUploadFailed: "⚠️ 上传失败: ",
      planTicketInvalid: "⚠️ 方案凭证已失效，请重新生成方案后再执行",
      remoteTurnSyncing: "⚠️ 该会话仍在同步另一端完成的回合，请稍后重试",
      mountCollectionFailed: "挂载知识集失败: ",
      metricUnavailable: "未提供",
      depsInstallManual: "当前缺失项无法一键安装，请按上方各缺失项的说明手动安装后重新检测。",
      remoteCmdNotAllowed: cmd => "远程控制不允许调用该命令：" + cmd,
      remoteDialogDesktop: "远程控制使用桌面端文件选择器",
      echoOtherPrefix: "(其他) ",
      newChatFallbackTitle: "新对话",
    },
  };
  // T4b keeps the lane-local body (not shelled out to the helpers cluster):
  // the official bt layers a uiDictionary fallback on top of BT_TABLE — during
  // the lazy-load window of the backend language chunk, steerFailedLost still
  // resolves copy in the current language (pinned by zap_withdraw_window).
  // Neither init caller in this tree (useBridge / main.jsx) passes injection
  // parameters, so uiDictionary is always null and this branch is currently a
  // dormant surface: product copy actually all comes from the hardcoded
  // BT_TABLE below (complete in all three languages); the steerFailedLost key
  // of the same name in the dictionary likewise has no consumer (round-9
  // review), kept as the established shape for future wiring.
  // Upstream bt is a pure cluster forwarder without this branch; do not revert
  // to the forwarder until upstream adopts it.
  function bt(key) {
    const lang = state.settings && state.settings.language;
    // Shared UI copy is loaded before render; normalize the backend Chinese tag too.
    if (key === "steerFailedLost" && uiDictionary) {
      const copy = uiDictionary[lang === "en" ? "en" : lang === "ja" ? "ja" : "zh"];
      if (copy && copy[key] !== undefined) return copy[key];
    }
    const m = lang === "en" ? BT_TABLE.en : lang === "ja" ? BT_TABLE.ja : BT_TABLE.zh;
    return m[key] === undefined ? BT_TABLE.zh[key] : m[key];
  }

  // Transfer badges are restored from message text, but messages persist in the
  // UI language used at send time; replay must match all three variants instead
  // of only the current language. Used for the review/plan wording keys.
  // 默认会话标题哨兵:三语兜底标题都视为占位(自动改名/显示映射的依据),
  // 与 web 桥和 main.jsx 的同款判断保持一致。
function isDefaultChatTitle(title) { return pinvouSharedtauriMain().isDefaultChatTitle(title); }

  // ── Per-session 工作集缓冲（多 session 并发）────────────────────
  // active session 的工作集 = state.* + 上面那批模块级 stream 变量(保持原逻辑零改动)。
  // 后台 session 的工作集存在 sessionStates[id];后台事件进来时临时把工作集切到对应
  // buffer 跑同步逻辑再切回(saveWorkingSetTo/loadWorkingSetFrom),期间 suppressNotify
  // 避免把后台渲染成 active。异步收尾(落盘)按显式 session_id 路由,不依赖工作集。
  const sessionStates = {};
  const authoritativeTranscriptSyncs = Object.create(null);
  let authoritySyncTraceSequence = 0;
  const scheduledRunSessionOwners = Object.create(null);
  let suppressNotify = false;
  function discardManagedAttachment(result) {
    const draftUploadId = result && result.__pinvouManagedDraftAttachmentId;
    if (draftUploadId) return invoke("cancel_draft_file_upload", { uploadId: draftUploadId })
      .catch(function (error) { console.warn("[attachment] failed to discard draft attachment", error); });
    const sessionId = result && result.__pinvouManagedAttachmentSessionId;
    if (!sessionId || !result.path) return Promise.resolve();
    return invoke("discard_dropped_attachment", { sessionId, path: result.path })
      .catch(function (error) { console.warn("[attachment] failed to discard managed attachment", error); });
  }
  // sessionId → true:标题当前是「卡牌占位名」(加卡时自动取的),可被首条用户消息覆盖。
  // 卡牌名只在「加了卡但还没开口」时当临时标题;一旦开始对话,对话内容更能区分同卡会话。
  // 内存态(不持久化):重启后丢标记仅影响「加卡→重启→才发首条消息」这一冷门路径。
  const personaPlaceholderTitles = {};
  const PINVOU_SCENE_EVENTS_STORAGE_PREFIX = "pinvou_scene_events_v1:";

function pinvouSceneStorageKey(sid) { return pinvouSharedtauriMain().pinvouSceneStorageKey(sid); }
function normalizePinvouSceneEvents(events) { return pinvouSharedtauriMain().normalizePinvouSceneEvents(events); }
function loadPinvouSceneEventsForSession(sid) { return pinvouSharedtauriMain().loadPinvouSceneEventsForSession(sid); }
  // A missing sidecar is a normal empty result (the backend returns []); only
  // unreadable/malformed/schema-invalid durable data reaches the catch. Scene tags
  // are decorative metadata, so a bad sidecar must not make the session unopenable —
  // but it must not be silent either, or a durable-data defect looks like "no tags".
  // Report it, then degrade to the local migration cache.
  // The same holds for the one-time localStorage→backend migration write: the session
  // switch path awaits this function bare, so letting a write error escape would abort
  // the switch over decorative metadata.
  function reportSidecarReadFailure(kind, sid, error) {
    console.warn(`[sidecar] ${kind} read failed for session ${sid}; falling back to the local cache`, error);
  }
  function reportSidecarWriteFailure(kind, sid, error) {
    console.warn(`[sidecar] ${kind} migration write failed for session ${sid}; keeping the local cache`, error);
  }
  async function syncPinvouSceneEventsForSession(sid) {
    const cached = loadPinvouSceneEventsForSession(sid);
    if (!sid) return cached;
    let remote;
    try {
      remote = normalizePinvouSceneEvents(
        await invoke("get_session_pinvou_scene_events", { sessionId: sid })
      );
    } catch (error) {
      reportSidecarReadFailure("pinvou scene", sid, error);
      return cached;
    }
    if (remote.length) {
      try {
        window.localStorage.setItem(pinvouSceneStorageKey(sid), JSON.stringify(remote));
      } catch { /* fall back to the remote data when the localStorage write fails */ }
      return remote;
    }
    if (cached.length) {
      try {
        await invoke("save_session_pinvou_scene_events", { sessionId: sid, events: cached });
      } catch (error) {
        reportSidecarWriteFailure("pinvou scene", sid, error);
      }
    }
    return cached;
  }
function recordPinvouSceneForMessage(sid, pos, scene) { return pinvouSharedtauriMain().recordPinvouSceneForMessage(sid, pos, scene); }
  // ── Steered-message sidecar（mid-turn steer 位置标记）──────────────
  // steer 落盘与普通 admission 对齐、不含 <turn_meta> 块（Rust sanitize 统一
  // 剥离），重载投影无法再借信封反推"非 turn admission"，因此结算时把
  // {pos, text} 显式持久化。text 用于压实/编辑漂移后的保守校验：重载时
  // 仅在 pos 处展示文本一致才打 steeredMidTurn，失配退化为普通 admission，
  // 与信封时代的最坏情况相同。
  const STEERED_MESSAGES_STORAGE_PREFIX = "pinvou_steered_messages_v1:";
  function steeredMessagesStorageKey(sid) {
    return STEERED_MESSAGES_STORAGE_PREFIX + String(sid || "").trim();
  }
  function normalizeSteeredMessages(events) {
    const byPos = {};
    (Array.isArray(events) ? events : []).forEach(function (event) {
      const pos = Number(event && event.pos);
      const text = String(event && event.text != null ? event.text : "");
      if (!Number.isFinite(pos) || pos < 0 || !text) return;
      byPos[Math.floor(pos)] = { pos: Math.floor(pos), text };
    });
    return Object.keys(byPos).map(function (key) { return byPos[key]; })
      .sort(function (left, right) { return left.pos - right.pos; });
  }
  function loadSteeredMessagesForSession(sid) {
    if (!sid || !window.localStorage) return [];
    try {
      return normalizeSteeredMessages(JSON.parse(window.localStorage.getItem(steeredMessagesStorageKey(sid)) || "[]"));
    } catch {
      return [];
    }
  }
  function saveSteeredMessagesForSession(sid, events) {
    if (!sid) return;
    const normalized = normalizeSteeredMessages(events);
    try {
      if (window.localStorage) {
        window.localStorage.setItem(steeredMessagesStorageKey(sid), JSON.stringify(normalized));
      }
    } catch {
      // localStorage 只作离线缓存，写失败不影响后端 sidecar。
    }
    Promise.resolve().then(function () {
      return invoke("save_session_steered_messages", {
        sessionId: sid,
        events: normalized,
      });
    }).catch(function () {});
  }
  async function syncSteeredMessagesForSession(sid) {
    const cached = loadSteeredMessagesForSession(sid);
    if (!sid) return cached;
    let remote;
    try {
      remote = normalizeSteeredMessages(
        await invoke("get_session_steered_messages", { sessionId: sid })
      );
    } catch (error) {
      reportSidecarReadFailure("steered messages", sid, error);
      return cached;
    }
    if (remote.length) {
      try {
        window.localStorage.setItem(steeredMessagesStorageKey(sid), JSON.stringify(remote));
      } catch { /* fall back to the remote data when the localStorage write fails */ }
      return remote;
    }
    if (cached.length) {
      try {
        await invoke("save_session_steered_messages", { sessionId: sid, events: cached });
      } catch (error) {
        reportSidecarWriteFailure("steered messages", sid, error);
      }
    }
    return cached;
  }
  // 合并写入一批 {pos, text}（同 pos 后写覆盖），并同步当前内存态（活动
  // session 写 state，后台 session 写其 buffer）。返回归一化后的完整列表。
  function recordSteeredMessages(sid, entries) {
    if (!sid || !Array.isArray(entries) || !entries.length) return;
    const base = sid === state.activeSessionId
      ? state.steeredMessages
      : (sessionStates[sid] && sessionStates[sid].steeredMessages) || loadSteeredMessagesForSession(sid);
    const merged = normalizeSteeredMessages([...(Array.isArray(base) ? base : []), ...entries]);
    if (sid === state.activeSessionId) state.steeredMessages = merged;
    else if (sessionStates[sid]) sessionStates[sid].steeredMessages = merged;
    saveSteeredMessagesForSession(sid, merged);
  }
  // 重载投影查询：pos 命中且展示文本一致才认（压实/编辑会让 pos 漂移，
  // 文本校验防止把别的 admission 误标为 steer）。
  function isSteeredMessagePos(pos, text) {
    const events = normalizeSteeredMessages(state.steeredMessages);
    for (let i = 0; i < events.length; i++) {
      if (events[i].pos === pos) return events[i].text === String(text || "");
    }
    return false;
  }
  const artifactTrackerFeature = installBridgeFeature("artifact-tracker", {
    state, invoke, sessionStates,
    notify,
    isScheduledRunSession,
  });
  const basename = artifactTrackerFeature.basename;
  const isAbsPath = artifactTrackerFeature.isAbsPath;
  const normalizedPath = artifactTrackerFeature.normalizedPath;
  const noteArtifactChange = artifactTrackerFeature.noteArtifactChange;
  const filterSessionArtifacts = artifactTrackerFeature.filterSessionArtifacts;
  // Wholesale artifact saves rebase from→to while a workspace_rebound mark
  // exists (round-B Major 1): a chat turn's buffer save must not durably
  // revert the backend lane's rebase of the persisted artifact paths.
  const rebaseArtifactPathsForRebind = artifactTrackerFeature.rebaseArtifactPathsForRebind;
  const isDeliverable = artifactTrackerFeature.isDeliverable;
  const trackArtifact = artifactTrackerFeature.trackArtifact;
  const markTurnDirtyArtifact = artifactTrackerFeature.markTurnDirtyArtifact;
  const untrackArtifact = artifactTrackerFeature.untrackArtifact;
  const findPresentedArtifact = artifactTrackerFeature.findPresentedArtifact;
  const updatePresentedArtifact = artifactTrackerFeature.updatePresentedArtifact;
  const reconcileArtifacts = artifactTrackerFeature.reconcileArtifacts;
  const extractArtifactPaths = artifactTrackerFeature.extractArtifactPaths;
  const fileMutationAction = artifactTrackerFeature.fileMutationAction;
  const isPresentArtifactTool = artifactTrackerFeature.isPresentArtifactTool;
  const artifactPathFromToolOutput = artifactTrackerFeature.artifactPathFromToolOutput;
  const shouldUseToolOutputAsArtifact = artifactTrackerFeature.shouldUseToolOutputAsArtifact;
  const presentArtifactAbsPath = artifactTrackerFeature.presentArtifactAbsPath;

  const chatFeature = installBridgeFeature("chat", {
    refreshAuthoritativeTurnTimeline: function (sid) {
      return chatEventsFeature.refreshAuthoritativeTurnTimeline(sid);
    },
    // Lazy accessor: chat is installed before the voice feature below, so the
    // function resolves the voice feature lazily; it is only ever called at
    // runtime, well after both features exist.
    voice: function () { return voiceFeature; },
    state, invoke, TAURI,
    // sessionStates (field shared by B/A): chat.js's background working sets
    // and queues read it; the A variant keeps it as a standalone constant
    // (the old remoteProxyDrafts concept was stripped along with the
    // closed-source chain), so do not drop this line when stripping
    // remote-control keys (sync fix).
    sessionStates,
    turnUsageDirty,
    personaPlaceholderTitles,
    renderMarkdown, safeConsoleInfo,
    recordAuthoritySyncDiagnostic,
    authoritySyncBufferSnapshot, bt,
    isDefaultChatTitle,
    notify,
    runSyncOnSession: function (...args) { return runSyncOnSession(...args); },
    // Lazy forwarder (chat-events is installed after this block): admission
    // rejection flushes the surviving post-tool bubbles' html synchronously
    // before resetting stream state, same shape as the web bridge; the chat
    // lane does not depend on chat-events internals directly and reaches them
    // through this host forwarder.
    flushPendingStreamRender: function () { return chatEventsFeature && chatEventsFeature.flushPendingStreamRender(); },
    // Shelled (#701 T0-c): after the chat domain's sendMessageToSession
    // delegates to the helpers, the shared implementation needs to touch the
    // LRU clock; lazy forwarder (sessionsFeature is installed after this).
    touchSessionBuffer: function (...args) { return touchSessionBuffer(...args); },
    startThinking: function (...args) { return startThinking(...args); },
    stopThinking: function (...args) { return stopThinking(...args); },
    ensureSessionBufferLoaded: function (...args) { return ensureSessionBufferLoaded(...args); },
    ensureSession: function (...args) { return ensureSession(...args); },
    getBuffer: function (...args) { return getBuffer(...args); },
    recordPinvouSceneForMessage,
    recordSteeredMessages,
    reconcileRemoteTurn: function (...args) { return reconcileRemoteTurn(...args); },
    markRemoteTurn: function (...args) { return markRemoteTurn(...args); },
    adoptManagedAttachments: function (...args) { return adoptManagedAttachments(...args); },
    discardManagedAttachment,
    isScheduledRunSession: function (...args) { return isScheduledRunSession(...args); },
    basename,
    userMessageDisplayText,
    extractArtifactPaths,
    fileMutationAction,
    parseScheduledTaskDraftFromText: function (...args) { return parseScheduledTaskDraftFromText(...args); },
    autoCreateScheduledTaskDraft: function (...args) { return autoCreateScheduledTaskDraft(...args); },
    get currentStreamText() { return currentStreamText; },
    set currentStreamText(value) { currentStreamText = value; },
    get currentStreamId() { return currentStreamId; },
    set currentStreamId(value) { currentStreamId = value; },
    get pendingAssistantText() { return pendingAssistantText; },
    set pendingAssistantText(value) { pendingAssistantText = value; },
    get pendingAssistantBlocks() { return pendingAssistantBlocks; },
    set pendingAssistantBlocks(value) { pendingAssistantBlocks = value; },
    get itemIdSeq() { return itemIdSeq; },
    set itemIdSeq(value) { itemIdSeq = value; },
  });
  const addChatItem = chatFeature.addChatItem;
  const toolCallAlreadyStarted = chatFeature.toolCallAlreadyStarted;
  const toolCallAlreadyFinished = chatFeature.toolCallAlreadyFinished;
  const hasChatItemForTool = chatFeature.hasChatItemForTool;
  const addSystemItem = chatFeature.addSystemItem;
  const addAuthoritySyncNotice = chatFeature.addAuthoritySyncNotice;
  const addOrMergePruneCompaction = chatFeature.addOrMergePruneCompaction;
  const timeStr = chatFeature.timeStr;
  const flushPendingTextBlock = chatFeature.flushPendingTextBlock;
  const flushAssistantMessageToHistory = chatFeature.flushAssistantMessageToHistory;
  const resetPendingAssistant = chatFeature.resetPendingAssistant;
  const isBusyFor = chatFeature.isBusyFor;
  const doSendFor = chatFeature.doSendFor;
  const flushQueued = chatFeature.flushQueued;
  const sendMessageToSession = chatFeature.sendMessageToSession;
  const sendMessage = chatFeature.sendMessage;
  const getComposerDraft = chatFeature.getComposerDraft;
  const setComposerDraft = chatFeature.setComposerDraft;
  const retryFirstTurn = chatFeature.retryFirstTurn;
  const prefillComposer = chatFeature.prefillComposer;
  const removeQueued = chatFeature.removeQueued;
  const prioritizeQueued = chatFeature.prioritizeQueued;
  const editQueued = chatFeature.editQueued;
  const steer = chatFeature.steer;
  const interruptAndSend = chatFeature.interruptAndSend;
  const interruptAndSendQueued = chatFeature.interruptAndSendQueued;
  const settleSteerCommitted = chatFeature.settleSteerCommitted;
  const settleSteerDropped = chatFeature.settleSteerDropped;
  const captureSteerPositions = chatFeature.captureSteerPositions;
  const summonPinvou = chatFeature.summonPinvou;
  const inspectPinvou = chatFeature.inspectPinvou;
  const resolvePinvouReview = chatFeature.resolvePinvouReview;
  const dismissPinvouReview = chatFeature.dismissPinvouReview;
  const cancelGeneration = chatFeature.cancelGeneration;

  const sessionsFeature = installBridgeFeature("sessions", {
    state, invoke, listen, notify,
    // The draft workspace picker uses the system directory dialog through the
    // bridge; React never touches Tauri globals directly.
    dialogOpen,
    sessionStates,
    scheduledRunSessionOwners,
    personaPlaceholderTitles, turnUsageDirty,
    // Clean host-side per-session side tables when a session buffer is
    // deleted/evicted (modeStateEpochs is defined later in this file, so
    // the reference cannot be passed in directly — a lazy-lookup hook).
    onSessionBufferPurged: function (id, reason) {
      delete modeStateEpochs[id];
      // The interaction cluster's mode-sync side tables (switch attempts,
      // settlement fences, unresolved-edit guards) must survive an LRU
      // capacity eviction ("evict") and clear only on real session
      // deletion ("delete"): an idle session whose engine hot-sync failed
      // keeps that engine across eviction (load_session preserves it), so
      // reopening reloads messages and the store mode without any
      // successful mode publication — purging the unresolved guard here
      // would let editLastTurn resend through an engine whose live posture
      // was never confirmed. Real deletion is covered twice (the shared
      // base's applyDeletedSession sweep and the gated call below), so the
      // tables stay bounded. The interaction cluster is declared later in
      // this closure — same lazy-lookup shape as modeStateEpochs, and
      // purges only run after setup.
      if (interactionFeature && interactionFeature.purgeModeSyncStateForSession && reason === "delete") {
        interactionFeature.purgeModeSyncStateForSession(id);
      }
      // The localStorage cache of scene events is the only recovery copy
      // when the sidecar save fails or we are offline
      // (savePinvouSceneEventsForSession intentionally swallows backend
      // failures; syncPinvouSceneEventsForSession replays from this
      // cache). LRU capacity eviction (reason === "evict") ≠ session
      // deletion: removing the key here would let one failed save +
      // eviction silently lose all scene mappings, and the key itself is
      // only a few hundred bytes — keeping it costs far less than losing
      // data. Clean only on real session deletion ("delete"), preventing
      // unbounded accumulation across historical sessions (~5MB shared
      // quota).
      if (id && reason === "delete" && window.localStorage) {
        // 移除失败非致命：存储键只是场景事件的去重缓存，丢失只会退回事件
        // 重放（round-12 L20-3 恢复丢失的理由）。
        try { window.localStorage.removeItem(PINVOU_SCENE_EVENTS_STORAGE_PREFIX + id); } catch { /* 缓存清理失败不致命 */ }
      }
      // Steer intermediates (stashed events / withdrawn texts / the
      // in-flight interrupt flag) are cleared together with the session: on
      // delete, the engine side is covered by SyncSession's SteerDropped; LRU
      // eviction (reason === "evict") also clears — the chip left the working
      // set with the buffer and no consumer remains for its events.
      if (id && typeof chatFeature.purgeSteerState === "function") {
        chatFeature.purgeSteerState(id);
      }
      // The approval-replay terminal-seq entry dies with the buffer: the
      // seq fence only guards snapshots against a LIVE session's replay, and
      // keeping deleted/evicted entries is the one map the purge sweep had
      // missed (round-8 L7-3).
      if (id && chatEventsFeature && typeof chatEventsFeature.purgeApprovalReplayTerminalSeq === "function") {
        chatEventsFeature.purgeApprovalReplayTerminalSeq(id);
      }
      // The streaming markdown render trailing-edge timers are recorded per
      // sid in a chat-events internal table; cancel them when the buffer is
      // evicted/deleted so a timer cannot fire after the buffer is rebuilt
      // (the callback has a currentStreamId guard, but clearing the entry is
      // what avoids leaving a dangling timer across lifecycles).
      // chatEventsFeature is initialized further down this file; purge only
      // happens at runtime, so there is no TDZ concern.
      if (id && chatEventsFeature && typeof chatEventsFeature.cancelStreamRenderTimers === "function") {
        chatEventsFeature.cancelStreamRenderTimers(id);
      }
    },
    runSyncOnSession, persistMessagesFor,
    // Approval-card replay (tri-mode): on session switch, re-insert missing approval
    // cards via get_pending_approvals (the user_input approach: never in messages.json, restored from the registry).
    addChatItem, timeStr,
    resetPendingAssistant: function (...args) { return resetPendingAssistant(...args); },
    stopThinking: function (...args) { return stopThinking(...args); },
    rerenderFromMessages,
    syncModeState: function (...args) { return syncModeState(...args); },
    applyAuthoritativeModeState,
    currentDraftModeState,
    syncActivePersona: function () { return syncActivePersona(); },
    syncMountedCollection: function () { return syncMountedCollection(); },
    reconcileArtifacts,
    loadSessionModel: function (...args) { return loadSessionModel(...args); },
    clearScheduledTaskSelection: function () { return clearScheduledTaskSelection(); },
    invalidateScheduledRecentRunsForSession: function (...args) { return invalidateScheduledRecentRunsForSession(...args); },
    setScheduledTaskError: function (...args) { return setScheduledTaskError(...args); },
    invalidateScheduledTaskReads: function (...args) { return invalidateScheduledTaskReads(...args); },
    applyScheduledRunViewed: function (...args) { return applyScheduledRunViewed(...args); },
    loadScheduledTaskRecentRuns: function (...args) { return loadScheduledTaskRecentRuns(...args); },
    addSystemItem, basename,
    isAbsPath,
    filterSessionArtifacts,
    scheduleShellPoll: function (...args) { return scheduleShellPoll(...args); },
    bt, userMessageDisplayText,
    loadPinvouSceneEventsForSession,
    syncPinvouSceneEventsForSession,
    reportSidecarReadFailure,
    loadSteeredMessagesForSession,
    syncSteeredMessagesForSession,
    loadMemoryOverview: function (...args) { return loadMemoryOverview(...args); },
    isScheduledRunSession,
    get currentStreamText() { return currentStreamText; },
    set currentStreamText(value) { currentStreamText = value; },
    get currentStreamId() { return currentStreamId; },
    set currentStreamId(value) { currentStreamId = value; },
    get pendingAssistantText() { return pendingAssistantText; },
    set pendingAssistantText(value) { pendingAssistantText = value; },
    get pendingAssistantBlocks() { return pendingAssistantBlocks; },
    set pendingAssistantBlocks(value) { pendingAssistantBlocks = value; },
    get itemIdSeq() { return itemIdSeq; },
    set itemIdSeq(value) { itemIdSeq = value; },
    get toolMeta() { return toolMeta; },
    set toolMeta(value) { toolMeta = value; },
  });
  const freshBuffer = sessionsFeature.freshBuffer;
  const getBuffer = sessionsFeature.getBuffer;
  const touchSessionBuffer = sessionsFeature.touchSessionBuffer;
  const purgeSessionBuffer = sessionsFeature.purgeSessionBuffer;
  const isScheduledRunTerminal = sessionsFeature.isScheduledRunTerminal;
  const rememberScheduledRunOwner = sessionsFeature.rememberScheduledRunOwner;
  const markScheduledInitialTurnTerminal = sessionsFeature.markScheduledInitialTurnTerminal;
  const saveWorkingSetTo = sessionsFeature.saveWorkingSetTo;
  const loadWorkingSetFrom = sessionsFeature.loadWorkingSetFrom;
  const ensureSessionBufferLoaded = sessionsFeature.ensureSessionBufferLoaded;
  const refreshHistoryList = sessionsFeature.refreshHistoryList;
  const enterDraft = sessionsFeature.enterDraft;
  const createNewSession = sessionsFeature.createNewSession;
  // Dormant surface (round-6 review, PR #940): no open-tree caller yet — the
  // export below is the contract pinned by tests/bridge_domain_contract.mjs
  // for the staged closed-domain entry points; see the disclosure in
  // bridge/sessions.js above createBackgroundSession. Do not delete.
  const materializeSession = sessionsFeature.materializeSession;
  const setDraftWorkspace = sessionsFeature.setDraftWorkspace;
  const pickDraftWorkspace = sessionsFeature.pickDraftWorkspace;
  const rememberDraftWorkspaceRecent = sessionsFeature.rememberDraftWorkspaceRecent;
  const getSessionWorkspaceBinding = sessionsFeature.getSessionWorkspaceBinding;
  const ensureSession = sessionsFeature.ensureSession;
  const hydratedMessageKey = sessionsFeature.hydratedMessageKey;
  const mergeHydratedChatItems = sessionsFeature.mergeHydratedChatItems;
  const switchToSession = sessionsFeature.switchToSession;
  const openScheduledRunChat = sessionsFeature.openScheduledRunChat;
  const exitScheduledRunChat = sessionsFeature.exitScheduledRunChat;
  const deleteSession = sessionsFeature.deleteSession;
  const renameSession = sessionsFeature.renameSession;
  const toggleSessionPinned = sessionsFeature.toggleSessionPinned;
  const archiveSession = sessionsFeature.archiveSession;
  const restoreArchivedSession = sessionsFeature.restoreArchivedSession;
  const exportSessionArchive = sessionsFeature.exportSessionArchive;
  const onSessionDeleted = sessionsFeature.onSessionDeleted;
  function runSyncOnSession(sid, fn) {
    if (!sid || sid === state.activeSessionId) { fn(); return; }
    const bg = sessionStates[sid]; if (!bg) return;
    touchSessionBuffer(sid, bg, isScheduledRunSession(sid));
    const realId = state.activeSessionId;
    // 进入时就把【当前完整工作集】落进 restoreBuffer：realId 为 null（草稿态）
    // 时也要保存——草稿态可能已含乐观的 modeState（如刚打开的多智能体开关）、
    // 未发送文本，finally 里不能拿全新 freshBuffer 覆盖（否则开关状态被后台
    // 会话事件冲掉，表现为"打开开关后被正在运行的对话覆盖成关"）。
    const restoreBuffer = realId ? getBuffer(realId) : freshBuffer();
    saveWorkingSetTo(restoreBuffer);
    loadWorkingSetFrom(bg);
    state.activeSessionId = sid;
    const prev = suppressNotify; suppressNotify = true;
    try { fn(); }
    finally {
      suppressNotify = prev;
      saveWorkingSetTo(bg);
      state.activeSessionId = realId;
      // 恢复的是进入时的同一工作集对象（草稿态下保留乐观 modeState /
      // 未发送文本——saveWorkingSetTo 已含 composerDraft），不是全新 buffer。
      loadWorkingSetFrom(restoreBuffer);
    }
  }
  // Aux chat domain: reuses the injected pieces from chat/sessions (isBusyFor,
  // the getBuffer family, ensureSessionBufferLoaded, purgeSessionBuffer,
  // touchSessionBuffer); it does not build its own state or event listeners.
  const auxChatFeature = installBridgeFeature("auxChat", {
    state, invoke, bt, sessionStates,
    ensureSessionBufferLoaded,
    purgeSessionBuffer,
    touchSessionBuffer,
    isBusyFor,
  });
  // ── modeState 权威写回收敛点（评审 P1）────────────────────────────
  // 任何「invoke 返回 / 事件负载」带来的权威 modeState 更新都必须走
  // applyAuthoritativeModeState：内部统一 bump per-session epoch（作废
  // 在途 syncModeState 的旧读取）+ 定向写回触发会话（await 期间用户可能
  // 已切走）。interaction / chat-events 两个 feature 共享同一份 epoch 表，
  // 散点手工 bump+写漏一处就会重现「旧读取覆盖权威值」竞态。
  const modeStateEpochs = {};
  function bumpModeStateEpoch(sid) {
    if (!sid) return;
    modeStateEpochs[sid] = (modeStateEpochs[sid] || 0) + 1;
  }
  function applyAuthoritativeModeState(sid, st) {
    bumpModeStateEpoch(sid);
    // Every authoritative mode-state landing (backend receipts and
    // chat:mode_changed broadcasts) refreshes the confirmed ask-on-guardrail
    // baseline used by setAskOnGuardrail's failure rollback.
    pinvouSharedtauriMain().rememberConfirmedAskOnGuardrail(sid, st.ask_on_guardrail);
    runSyncOnSession(sid || state.activeSessionId, function () {
      // tri-mode (#tri-mode safety model): the authoritative modeState shape grows to
      // { mode, multiAgent, askOnGuardrail }. A missing ask_on_guardrail defaults to on
      // (backend default_true; older backend payloads without the key are not flipped off).
      // A missing multi_agent (chat:mode_changed only carries mode/ask_on_guardrail) means
      // the payload does not carry the field — keep this session's current display, never mis-set false.
      state.modeState = {
        // Malformed payload fallback is "auto", not "yolo": the widest mode
        // is the worst-direction lie (the same fail-safe direction the
        // round-2 read fallbacks adopted) — a missing mode must display as
        // the conservative lane default, never as full-auto (round-8 L7-4).
        mode: st.mode || "auto",
        multiAgent: st.multi_agent === undefined
          ? !!(state.modeState && state.modeState.multiAgent)
          : !!st.multi_agent,
        askOnGuardrail: st.ask_on_guardrail == null ? true : !!st.ask_on_guardrail,
      };
    });
  }

  // The draft-state (no active session) modeState: take the current lane's
  // global default. Two-lane semantics (design merged into work, #428):
  // the draft display = this lane's global default. A draft bound to a
  // workspace aligns with the code lane's safety posture: show the code
  // lane's global default, falling back to plan on first use (read-only is
  // the safe side, same as the code page's draft fallback). Unbound drafts
  // fall back to auto (v3.5 reconciliation): that is what the backend
  // resolves for a fresh unbound plain session (`resolved_default_mode`),
  // so the chip no longer advertises Yolo for a session that will
  // materialize in Auto.
  function currentDraftModeState() {
    const boundDraft = !!state.draftWorkspacePath;
    // Bound drafts always show the code lane default; unbound drafts follow the
    // current lane (design was merged into work, #428).
    const lane = boundDraft || state.modeLane === "code" ? "code" : "work";
    const d = state.modeDefaults && state.modeDefaults[lane];
    return { mode: d || (boundDraft ? "plan" : "auto"), multiAgent: false };
  }

  // The mode a chat draft WILL run once a workspace pick binds it (review
  // #484 round-11 M6): grant-notice surfaces must describe the post-binding
  // posture — bound drafts align with the code lane's safety posture
  // (currentDraftModeState's bound arm), so the composer chip and the
  // pre-grant notice must agree instead of the notice reading the unbound
  // snapshot while the chip flips to plan.
  function boundDraftMode() {
    const d = state.modeDefaults && state.modeDefaults.code;
    return d || "plan";
  }

  // 事件监听器统一入口:按 payload.session_id 路由同步逻辑;后台变更后补一次 notify 刷新列表。
function markRemoteTurn(sid, buf, preserveCommittedRevision, cause) { return pinvouSharedtauriMain().markRemoteTurn(sid, buf, preserveCommittedRevision, cause); }
function onSessionEvent(e, fn, options) {
  // 流式热路径打分段探针（接收→调度→派发→下一帧），只在段间隔超阈值时
  // 上报一条无内容记录；失败路径见 shared/render-stage-probe.js。实现在共享
  // 模块（评审 rebase 指示），这里在委托外面包一层，不侵入其内部结构。
  const eventNameForProbe = String((e && e.event) || "");
  // r9 P1 旁支1：空文本 reasoning_delta 的监听器会提前 return（chat-events
  // 的 if (!text) return），此后无人调度发布——begin 了就成滞留条目，下一个
  // 无关事件把它盖章成活跃会话上的假 stall（受控时钟 200ms 实测）。空文本
  // 根本不是渲染事件，跳过 begin。
  const emptyReasoningDelta =
    eventNameForProbe === "chat:reasoning_delta" && !(e && e.payload && e.payload.text);
  if (
    /^chat:(delta|reasoning_delta)$/.test(eventNameForProbe) &&
    !emptyReasoningDelta &&
    window.RenderStageProbe
  ) {
    try { window.RenderStageProbe.begin(e && e.payload && e.payload.session_id); } catch { /* no-op by design; see surrounding context */ }
  }
  return pinvouSharedtauriMain().onSessionEvent(e, fn, options);
}

function isScheduledRunSession(sid) { return pinvouSharedtauriMain().isScheduledRunSession(sid); }

  // Transcript persistence is authoritative in Rust. The UI only persists the
  // presentation-side artifact index and derives the optional auto-title.
  // T4b 保留 lane 本体（不壳化）：官方 persistMessagesFor 自动标题按 user 轮次
  // 落空即顺延到下一条可展示 user 消息（scheduled_tasks_unit 场景 1b 钉住），
  // helpers/upstream 版只取首条 user——上游采纳前 tauri lane 不回退；与 T4a
  // 保留的 web lane 本体同判，fork-modifications §12 分歧登记随迁。
  // eslint-disable-next-line sonarjs/cognitive-complexity -- legacy view/state aggregator; splitting needs a dedicated design (complexity measured on the merged port, not a regression introduced by this branch)
  async function persistMessagesFor(sid) {
    if (!sid) return;
    if (isScheduledRunSession(sid)) return;
    // 代码会话（品悟原生/ACP）不在 list_sessions 里：它不是桥接聊天会话——
    // 消息由后端 persist_chat_engine_state 持久化、标题由后端自动命名管理。
    // 跳过产物索引与自动重命名：meta 缺失时 msgs 会错读 active 聊天 state 的
    // 首条用户消息，把别的会话文本命名到代码会话上。正常聊天会话经
    // ensureSession 创建后即 refreshHistoryList 入列，!meta 只会命中非桥接会话。
    const meta = state.sessions.find(function (s) { return s.id === sid; });
    if (!meta) return;
    const buf = sid === state.activeSessionId ? null : sessionStates[sid];
    const msgs = buf ? buf.messages : state.messages;
    const arts = filterSessionArtifacts(buf ? buf.artifacts : state.artifacts, sid);
    if (buf) buf.artifacts = arts;
    else state.artifacts = arts;
    try {
      try { await invoke("save_session_artifacts", { id: sid, paths: rebaseArtifactPathsForRebind(sid, arts.map(function (a) { return a.path; })) }); } catch { /* no-op by design; see surrounding context */ }
      if (isDefaultChatTitle(meta.title) || personaPlaceholderTitles[sid] === meta.title) {
        // 自动命名以持久状态为准（round-14 评审 P2）：缓存 meta 可能落后——
        // 另一端已保存 composer 题名（或用户手工改名）而本端列表未刷新时，
        // 按缓存默认名推导的标题会把已保存的正确题名覆盖回去（rename_session
        // 会真正写回）。落笔前重读持久标题：权威非默认即同步缓存并跳过。
        //
        // 资格通过即固定比较基线（2026-11-28 评审 P2）：meta 与列表缓存是同一
        // 对象——refreshHistoryList 失败时 catch 分支保留原数组（同一批对象），
        // 等待窗口内落下的手工改名会把它原地更新（renameSession 直接写
        // s.title）。收养判定与 CAS 期望值若继续读 meta.title，读到的是改名后
        // 的新值：两边相等让自动命名继续，且新手工标题恰好成为条件写的期望
        // 值，写入成功即覆盖用户刚保存的标题。改为快照资格检查时的标题，刷新
        // 后按快照复核：快照≠刷新值即收养跳过；刷新失败退回快照做期望值，后
        // 端已落下的改名必然让 CAS 失配，自动命名放弃并收养持久真值。
        const cachedTitle = meta.title;
        let persistedTitle = null;
        try {
          await refreshHistoryList();
          const freshMeta = (state.sessions || []).find(function (s) { return s.id === sid; });
          if (freshMeta) persistedTitle = freshMeta.title;
        } catch { /* no-op by design; see surrounding context */ }
        // 占位名（卡牌/人格占位）本身要被首发正文替换（2026-11-27 评审 P2）：
        // 持久标题若仍是本端占位名（无他端落笔），继续走占位转换；仅当持久
        // 标题是另一端已保存的非占位题名（≠资格检查时的本地缓存）时才收养并
        // 跳过。
        if (persistedTitle != null && !isDefaultChatTitle(persistedTitle) && persistedTitle !== cachedTitle) {
          meta.title = persistedTitle;
          delete personaPlaceholderTitles[sid];
          return;
        }
        // 自动标题复用展示层过滤（与 web 侧一致）：内部信封/子智能体交接不参与
        // 命名；hideInternalEnvelope=true 同时剥离 turn_meta/system-reminder 元数据
        // 块，避免 XML 痕迹进 sidebar 标题。
        let titleText = "";
        msgs.some(function (message) {
          if (!message || message.role !== "user") return false;
          // The session-mention injection block (the ## Referenced chats contract
          // at the head of a message) is not user body text and never feeds
          // auto-titling; the single source of the contract parsing is
          // features/chat/session-mention.js (published via the window global —
          // classic-script bridges do not import features back).
          // The received cross-session message block (features/messaging
          // delivery of send_message_to_session) is stripped OUTERMOST first —
          // the sender block wraps the body and the body may itself start with
          // a mention block; the order matches chat.rs's
          // first_send_title_source and UserBubble's parse order.
          titleText = userMessageDisplayText(message.content || [], true);
          // 场景路由载荷是最外层包装（场景生产者包裹 composer 原文）：跨端占位
          // 转换消费的持久消息是包装后的路由载荷，先解包取回 composer 原文，
          // 否则提示词片段会进侧栏标题（2026-11-27 评审 P2，与 chat.rs
          // auto_title_source 消费 title_text 同语义）。题名源解析同时剥掉
          // 权威转写末尾的附件 JSON 行（载荷以其结尾会让逐字节互逆失败），
          // 并带回首附件名：正文为空（纯附件/仅引用+附件）时标题取首附件名，
          // 与 chat.rs 的 fallback 同语义（2026-11-27 评审 P2）。识别为场景
          // 包装但解不开（旧版本文案、无场景提示）时本条不参与命名并停止
          // 搜索——保留原标题，分隔线与指引残段不得存成标题。
          let titleAttachmentName = "";
          const sceneTitleParser = window.__PINVOU_SCENE_PAYLOAD__ && window.__PINVOU_SCENE_PAYLOAD__.sceneTitleSource;
          if (sceneTitleParser) {
            const sceneTitle = sceneTitleParser(titleText);
            if (!sceneTitle) { titleText = ""; return true; }
            titleAttachmentName = sceneTitle.attachmentNames[0] || "";
            titleText = sceneTitle.text;
          }
          const splitMessage = window.__PINVOU_SESSION_MESSAGE__ && window.__PINVOU_SESSION_MESSAGE__.splitSessionMessageBlock;
          if (splitMessage) titleText = splitMessage(titleText).text.trim();
          const splitMention = window.__PINVOU_SESSION_MENTION__ && window.__PINVOU_SESSION_MENTION__.splitSessionMentionBlock;
          if (splitMention) titleText = splitMention(titleText).text.trim();
          if (!titleText && titleAttachmentName) titleText = titleAttachmentName;
          return !!titleText;
        });
        if (titleText) {
          const newTitle = titleText.slice(0, 20);
          // 自动落笔走条件写（2026-11-27 评审 P2）：以最近读到的持久标题为期望值
          // 做 CAS——列表刷新失败时退回资格检查时的快照名（2026-11-28 评审 P2：
          // meta.title 可能已被等待窗口内的手工改名原地更新，不得作为期望值），
          // 读取与落笔之间落下的手工改名/另一端题名不会被无条件覆盖；CAS 失败
          // 即放弃本次写入并收养持久真值。
          const landed = await invoke("rename_session", {
            id: sid,
            title: newTitle,
            expectedTitle: persistedTitle == null ? cachedTitle : persistedTitle,
          });
          if (landed === false) {
            delete personaPlaceholderTitles[sid];
            try {
              await refreshHistoryList();
              const fresh = (state.sessions || []).find(function (s) { return s.id === sid; });
              if (fresh) meta.title = fresh.title;
            } catch { /* no-op by design; see surrounding context */ }
          } else {
            meta.title = newTitle;
            delete personaPlaceholderTitles[sid]; // 已被对话内容命名,卸下占位标记
          }
        }
      }
    } catch (e) { console.warn("persist failed", e); }
  }

// 权威 reconcile 成功后的工作集落盘 + buffer 终态复位在 shared base（web 车道同段逐字一致）
function commitReconciledWorkingSet(sid, buf, saved) { return pinvouSharedtauriMain().commitReconciledWorkingSet(sid, buf, saved); }

  async function reconcileRemoteTurn(sid) {
    if (!sid) return true;
    const buf = sessionStates[sid];
    if (!buf || (!buf.remoteTurnActive && !buf.remoteTerminalSeen)) return true;
    if (!buf.remoteTerminalSeen && isBusyFor(sid)) {
      recordAuthoritySyncDiagnostic("reconcile_deferred_busy", authoritySyncBufferSnapshot(sid, buf));
      return false;
    }
    if (authoritativeTranscriptSyncs[sid]) {
      recordAuthoritySyncDiagnostic("reconcile_joined_inflight", authoritySyncBufferSnapshot(sid, buf));
      return authoritativeTranscriptSyncs[sid];
    }
    const traceId = "authority_reconcile_" + Date.now().toString(36) + "_" + (++authoritySyncTraceSequence);
    const expectedAssistantKey = buf.remoteTerminalSeen
      ? String(buf.remoteExpectedAssistantKey || "")
      : "";
    // A committed transcript revision is the backend's canonical identity for
    // this turn. Prefer it over presentation-derived message equality: native
    // tools may normalize blocks between streamed events and durable storage
    // without changing the committed conversation.
    let expectedCommittedRevision = buf.remoteTerminalSeen
      ? String(buf.remoteCommittedRevision || "")
      : "";
    const minimumTerminalMessageCount = expectedAssistantKey && Array.isArray(buf.messages)
      ? buf.messages.length
      : 0;
    recordAuthoritySyncDiagnostic("reconcile_started", Object.assign({
      trace_id: traceId,
      expected_committed_revision: expectedCommittedRevision,
      minimum_terminal_message_count: minimumTerminalMessageCount,
    }, authoritySyncBufferSnapshot(sid, buf)));
    const sync = (async function () {
      for (let attempt = 0; attempt < 6; attempt++) {
        if (attempt) await new Promise(function (resolve) { setTimeout(resolve, 250); });
        // A reconnect/replay can deliver the commit marker just after done,
        // and a newer turn's commit can land while this retry window is open.
        // Re-read the live revision every attempt so a bumped expected value
        // converges instead of comparing a stale one (which would report a
        // false unsynced warning and block queued sends until the next event).
        if (buf.remoteTerminalSeen) {
          expectedCommittedRevision = String(buf.remoteCommittedRevision || "");
        }
        const attemptStartedAt = Date.now();
        try {
          const saved = await invoke("load_session", { id: sid, setActive: false });
          if (!saved || !Array.isArray(saved.messages)) {
            recordAuthoritySyncDiagnostic("reconcile_attempt_rejected", {
              trace_id: traceId, session_id: sid, attempt: attempt + 1,
              reason: "invalid_snapshot", elapsed_ms: Date.now() - attemptStartedAt,
              snapshot_present: !!saved,
            });
            continue;
          }
          const savedRevision = String(saved.transcript_revision || saved.transcriptRevision || "");
          // 仅当快照确实携带 revision 时才用严格相等作为权威屏障;旧后端/旧契约
          // 不含该字段时降级到消息数与 assistant 身份校验,避免「期望非空但快照
          // 无字段」导致对账必然失败(每轮误报)。
          if (expectedCommittedRevision && savedRevision) {
            if (savedRevision !== expectedCommittedRevision) {
              recordAuthoritySyncDiagnostic("reconcile_attempt_rejected", {
                trace_id: traceId, session_id: sid, attempt: attempt + 1,
                reason: "revision_mismatch", elapsed_ms: Date.now() - attemptStartedAt,
                expected_committed_revision: expectedCommittedRevision,
                saved_revision: savedRevision,
                saved_message_count: saved.messages.length,
              });
              continue;
            }
          } else {
            if (minimumTerminalMessageCount && saved.messages.length < minimumTerminalMessageCount) {
              recordAuthoritySyncDiagnostic("reconcile_attempt_rejected", {
                trace_id: traceId, session_id: sid, attempt: attempt + 1,
                reason: "message_count_short", elapsed_ms: Date.now() - attemptStartedAt,
                expected_committed_revision: expectedCommittedRevision,
                saved_revision: savedRevision,
                minimum_terminal_message_count: minimumTerminalMessageCount,
                saved_message_count: saved.messages.length,
              });
              continue;
            }
          }
          if ((!expectedCommittedRevision || !savedRevision) && expectedAssistantKey) {
            const hasExpectedAssistant = saved.messages.some(function (message) {
              return message && message.role === "assistant" &&
                hydratedMessageKey(message, isScheduledRunSession(sid)) === expectedAssistantKey;
            });
            if (!hasExpectedAssistant) {
              recordAuthoritySyncDiagnostic("reconcile_attempt_rejected", {
                trace_id: traceId, session_id: sid, attempt: attempt + 1,
                reason: "assistant_identity_missing", elapsed_ms: Date.now() - attemptStartedAt,
                expected_committed_revision: expectedCommittedRevision,
                saved_revision: savedRevision,
                expected_assistant_key_length: expectedAssistantKey.length,
                saved_message_count: saved.messages.length,
                saved_roles: saved.messages.map(function (message) { return message && message.role || "invalid"; }).slice(-12),
              });
              continue;
            }
          }
          // 写入前回合归属校验（与 web 版对齐，审计 #257）：重试窗口内新回合
          // 可能已开始（markRemoteTurn 置 busy/remoteTurnActive、重置 revision），
          // 此时用旧终稿重建工作集会截断新回合直播流——放弃本轮对账，由新回合
          // 自己的 done 事件重新对账。放弃条件只用 busy：不能用 remoteTurnActive
          // （正常远端回合 done 后它恒为 true），也不能用 !remoteTerminalSeen
          // （scheduled run 因 requiresAuthorityReconcile=false 不置 terminalSeen，
          // 但 flushQueued 仍会走 reconcile，会误伤）。
          if (buf.busy) return false;
          // 工作集落盘 + buffer 终态复位统一在 shared/bridge-shared-helpers.js 的
          // commitReconciledWorkingSet（web 车道同段逐字一致）；
          // reconcile_succeeded 诊断（桌面/web 字段集不同）留在各 lane。
          commitReconciledWorkingSet(sid, buf, saved);
          recordAuthoritySyncDiagnostic("reconcile_succeeded", Object.assign({
            trace_id: traceId,
            attempt: attempt + 1,
            elapsed_ms: Date.now() - attemptStartedAt,
            saved_revision: savedRevision,
            saved_message_count: saved.messages.length,
          }, authoritySyncBufferSnapshot(sid, buf)));
          return true;
        } catch {
          recordAuthoritySyncDiagnostic("reconcile_attempt_failed", {
            trace_id: traceId,
            session_id: sid,
            attempt: attempt + 1,
            reason: "load_session_error",
            error_category: "snapshot_load_failed",
            error_present: true,
            elapsed_ms: Date.now() - attemptStartedAt,
            expected_committed_revision: expectedCommittedRevision,
          });
        }
      }
      recordAuthoritySyncDiagnostic("reconcile_exhausted", Object.assign({
        trace_id: traceId,
        attempts: 6,
        expected_committed_revision: expectedCommittedRevision,
        minimum_terminal_message_count: minimumTerminalMessageCount,
      }, authoritySyncBufferSnapshot(sid, buf)));
      return false;
    })();
    authoritativeTranscriptSyncs[sid] = sync;
    try { return await sync; }
    finally { if (authoritativeTranscriptSyncs[sid] === sync) delete authoritativeTranscriptSyncs[sid]; }
  }

  // ── Pub/Sub ──────────────────────────────────────────────────────
  let subscribers = [];
  // FE14 wave 5：切片字段注册表统一在 shared/bridge-shared-helpers.js（两 lane 一份）；
  // 与 main.jsx 的 APP_BRIDGE_STATE_DOMAINS 的同步由 tests/bridge_state_domains.test.mjs 锁定。
  const STATE_SLICE_FIELDS = window.PinvouBridgeShared.STATE_SLICE_FIELDS;
  function snapshotStateSlice(domain) {
    const fields = STATE_SLICE_FIELDS[domain];
    if (!fields) throw new Error("Unknown Tauri bridge state slice: " + domain);
    const slice = {};
    for (let i = 0; i < fields.length; i++) slice[fields[i]] = state[fields[i]];
    if (typeof structuredClone === "function") {
      try { return structuredClone(slice); } catch { /* no-op by design; see surrounding context */ } // safari14-ok: typeof-guarded with JSON fallback
    }
    return JSON.parse(JSON.stringify(slice));
  }
  function snapshotStateSlices(domains) {
    if (!Array.isArray(domains) || domains.length === 0) {
      throw new Error("Tauri bridge state.getMany requires at least one domain");
    }
    const result = {};
    for (let i = 0; i < domains.length; i++) Object.assign(result, snapshotStateSlice(domains[i]));
    return result;
  }
  // Subscription snapshots are immutable persistent projections. The first
  // projection detaches nested state; later notifications reconcile against it
  // and allocate only changed paths. Long transcripts therefore stay shared
  // between snapshots while an in-place streaming item mutation still produces
  // a stable new item for subscribers. get/getMany retain their deep-copy API.
function subscriptionStateValue(value, previous, ancestors) { return pinvouSharedtauriMain().subscriptionStateValue(value, previous, ancestors); }

  // Slice caches are invalidated by the single publication revision: #727
  // replaced per-domain precise publication with one host-snapshot publish
  // per notify, so every domain advances together.
  const subscriptionSliceCache = Object.create(null);
  let subscriptionSliceRevision = 0;
  function subscriptionStateSlice(domain) {
    const fields = STATE_SLICE_FIELDS[domain];
    if (!fields) throw new Error("Unknown Tauri bridge state slice: " + domain);
    const cached = subscriptionSliceCache[domain];
    const revision = subscriptionSliceRevision;
    if (cached && cached.revision === revision) return cached.snapshot;
    const current = {};
    for (let i = 0; i < fields.length; i++) {
      current[fields[i]] = state[fields[i]];
    }
    const snapshot = subscriptionStateValue(current, cached && cached.snapshot);
    subscriptionSliceCache[domain] = { revision, snapshot };
    return snapshot;
  }
  // Multi-domain reads go through the same per-domain slice cache as
  // single-domain reads; the combined object is frozen fresh per call. This
  // function runs once per subscription (the warm-up below) — the
  // per-notification snapshot is the closure's own lastSlices/lastResult
  // identity cache, so no per-call memoization belongs here. (A keyed
  // multi-domain cache stood here briefly and was removed: it is cold-path
  // code, and the identity contract it pinned is already enforced by the
  // closure and pinned in tauri_bridge_state_identity.test.mjs.)
  function subscriptionStateSlices(domains) {
    if (!Array.isArray(domains) || domains.length === 0) {
      throw new Error("Tauri bridge state.subscribeMany requires at least one domain");
    }
    const result = {};
    for (let i = 0; i < domains.length; i++) {
      Object.assign(result, subscriptionStateSlice(domains[i]));
    }
    return Object.freeze(result);
  }
  // 远端实时快照已由 transcript 事件流(chat:transcript_committed 等)承载:
  // 旧 publishRemoteLiveSnapshot 调用的 remote_control_publish_event 命令名
  // 在 Rust 侧从未注册("session_snapshot" 也不在任何事件白名单),属 v1
  // 遗留死调用,已删除。

  let notificationQueue = [];
  let notificationDispatching = false;
  // React subscribes before lifecycle.init() finishes. The independent startup
  // loaders therefore used to expose a succession of partial snapshots and
  // re-render the root once per completed IPC. Keep their state ownership and
  // parallelism, but publish the initialized state as one coherent revision.
  let startupNotificationBatching = false;
  let refreshActiveStreamRender = null;
  function notify() {
    if (suppressNotify || startupNotificationBatching) return;
    if (refreshActiveStreamRender) refreshActiveStreamRender();
    // 会话列表「工作中」指示:active 取活动工作集 state.busy,其余取各自 buffer.busy
    state.sessionBusy = {};
    for (const id in sessionStates) state.sessionBusy[id] = !!sessionStates[id].busy;
    if (state.activeSessionId) state.sessionBusy[state.activeSessionId] = !!state.busy;
    subscriptionSliceRevision += 1;
    // Membership and state are fixed when a round is queued. Subscribe or
    // unsubscribe during a callback affects only rounds queued afterwards.
    const members = [...subscribers];
    notificationQueue.push(members.map(function (subscriber) {
      return { callback: subscriber.callback, snapshot: subscriber.snapshot() };
    }));
    if (notificationDispatching) return;
    notificationDispatching = true;
    try {
      while (notificationQueue.length) {
        const round = notificationQueue.shift();
        for (let i = 0; i < round.length; i++) round[i].callback(round[i].snapshot);
      }
    } catch (error) {
      // Preserve synchronous callback error propagation. Later queued rounds may
      // depend on the interrupted callback, so discard them instead of replaying
      // stale work on the next notification.
      notificationQueue = [];
      throw error;
    } finally {
      notificationDispatching = false;
    }
  }
  function subscribe(snapshot, callback) {
    const subscriber = { snapshot, callback };
    subscribers.push(subscriber);
    return function () {
      subscribers = subscribers.filter(function (candidate) { return candidate !== subscriber; });
    };
  }
  function subscribeStateSlice(domain, fn) {
    subscriptionStateSlice(domain);
    return subscribe(function () { return subscriptionStateSlice(domain); }, fn);
  }
  function subscribeStateSlices(domains, fn) {
    subscriptionStateSlices(domains);
    // Re-read every domain slice on each round: subscriptionStateValue's
    // structural comparison guarantees slice identity (same content <=> same
    // reference), so the combined object only needs rebuilding when one of the
    // subscribed slices changes identity. Publications for unrelated domains
    // reuse the previous combined object so React's Object.is check skips the
    // render; the callback still fires on every notification, matching the
    // single-domain subscription contract. Mirrors the web domain adapter's
    // stablePick semantics.
    let lastSlices = Array.from({ length: domains.length });
    let lastResult = null;
    return subscribe(function () {
      let changed = !lastResult;
      const slices = Array.from({ length: domains.length });
      for (let i = 0; i < domains.length; i++) {
        slices[i] = subscriptionStateSlice(domains[i]);
        if (slices[i] !== lastSlices[i]) changed = true;
      }
      if (changed) {
        const result = {};
        for (let j = 0; j < slices.length; j++) {
          Object.assign(result, slices[j]);
        }
        lastSlices = slices;
        lastResult = Object.freeze(result);
      }
      return lastResult;
    }, fn);
  }

  const scheduledFeature = installBridgeFeature("scheduled", { state, notify, invoke, bt, runSyncOnSession, addSystemItem, rememberScheduledRunOwner, isScheduledRunTerminal, purgeSessionBuffer, createNewSession, prefillComposer, sessionStates });
  const applyScheduledRunViewed = scheduledFeature.applyScheduledRunViewed;
  const invalidateScheduledTaskReads = scheduledFeature.invalidateScheduledTaskReads;
  const invalidateScheduledRecentRunsForSession = scheduledFeature.invalidateScheduledRecentRunsForSession;
  const scheduleScheduledRunRefresh = scheduledFeature.scheduleScheduledRunRefresh;
  const setScheduledTaskError = scheduledFeature.setScheduledTaskError;
  const dismissScheduledTaskError = scheduledFeature.dismissScheduledTaskError;
  const selectScheduledTask = scheduledFeature.selectScheduledTask;
  const clearScheduledTaskSelection = scheduledFeature.clearScheduledTaskSelection;
  const parseScheduledTaskDraftFromText = scheduledFeature.parseScheduledTaskDraftFromText;
  const autoCreateScheduledTaskDraft = scheduledFeature.autoCreateScheduledTaskDraft;
  const loadScheduledTasks = scheduledFeature.loadScheduledTasks;
  const loadScheduledTaskRecentRuns = scheduledFeature.loadScheduledTaskRecentRuns;
  const refreshScheduledTaskData = scheduledFeature.refreshScheduledTaskData;
  const createScheduledTask = scheduledFeature.createScheduledTask;
  const updateScheduledTask = scheduledFeature.updateScheduledTask;
  const pauseScheduledTask = scheduledFeature.pauseScheduledTask;
  const resumeScheduledTask = scheduledFeature.resumeScheduledTask;
  const deleteScheduledTask = scheduledFeature.deleteScheduledTask;
  const runScheduledTaskNow = scheduledFeature.runScheduledTaskNow;
  const startScheduledTaskChat = scheduledFeature.startScheduledTaskChat;
  // ── Session management ───────────────────────────────────────────
  const PLAN_TOOLS = new Set(["update_plan", "checklist_write", "todo_write"]);

  // tool_result.content 可能是 string 或 Anthropic content blocks 数组，归一成纯文本。



function toolResultDisplayContent(content) { return pinvouSharedtauriMain().toolResultDisplayContent(content); }

  // plan 类工具结果格式："...updated:\n{json}"——切第一个换行后 parse（与 engine.rs 一致）。

  // request_user_input 结果是纯 JSON {answers:[{id,label,value}]}（turn_loop.rs ToolResult::json）。
  // 按 question.id 匹配，还原成 UserInputCard 的 answers 数组（顺序对齐 questions）。
  // multi_select 多选保留全部同 id 答案、不塌缩（与 code-native-lane parseNativeUserAnswers 对齐）。

  // careful hook 拦截结果(shell.rs BLOCKED 固定格式)→ 反解出 careful_blocked 卡所需 metadata。
  // metadata 不进持久化 messages,session 重载只能从 tool_result 文本识别,否则 🛑 红卡重启即丢。

  function isInternalUserMessage(blocks) {
    return window.PinvouBridgeMessages.isInternalUserMessage(blocks);
  }

  function isInternalRuntimeEnvelopeText(value) {
    return window.PinvouBridgeMessages.isInternalRuntimeUserMessage(value);
  }

  function isKnownInternalMetadataBlock(value) {
    return window.PinvouBridgeMessages.isKnownInternalMetadataBlock(value);
  }

  // Engine 的运行时恢复提示为了兼容模型协议会以 role=user 持久化，但它不是用户输入。
  // 子智能体完成交接同理：结果必须留在父模型上下文，但不能冒充用户消息上屏。
  // 原始 blocks 必须保留给模型续聊；展示层只隐藏该内部消息，避免伪装成用户气泡/新 Turn。
  // 定时会话还会过滤送模 envelope，只投影真实任务正文。
  // T4b 保留 lane 本体（不壳化）：官方版以 isInternalUserMessage(blocks) +
  // isKnownInternalMetadataBlock（bridge-messages F 谓词）判定并就地过滤元数据块，
  // helpers/upstream 版走 isInternalRuntimeUserMessage/provenance 且不滤
  // isKnownInternalMetadataBlock——桥消息 F 面（t4-ledger），上游采纳前不回退。
  function userMessageDisplayText(blocks, hideInternalEnvelope) {
    let textParts = (Array.isArray(blocks) ? blocks : [])
      .filter(function (block) { return block && block.type === "text"; })
      .map(function (block) { return String(block.text || ""); });
    if (isInternalUserMessage(blocks)) return "";
    textParts = textParts.filter(function (text) { return !isKnownInternalMetadataBlock(text); });
    if (!hideInternalEnvelope) return textParts.join("");

    return textParts.filter(function (text) {
      const trimmed = text.trim();
      return !(
        (trimmed.indexOf("<turn_meta>") === 0 && trimmed.endsWith("</turn_meta>")) ||
        trimmed === "<turn_meta_unchanged />"
      );
    }).map(function (text) {
      return text.replace(/^\s*<system-reminder>[\s\S]*?<\/system-reminder>\s*/, "");
    }).join("");
  }


  // ── Rerender from messages (session restore) ─────────────────────
  // opts.keepLiveToolMeta: passed when hydrating a live session
  // (hydrateLiveSession) — the buffer's toolMeta may hold entries for
  // in-flight tools (tool_use not yet in messages), and clearing it would
  // leave the later chat:tool_end without its meta (stuck selection
  // card / degraded artifact card).

  function rerenderFromMessages(opts) {let pinvouSharedtauriMainN99856Cache = null;
function pinvouSharedtauriMainN99856() {
  if (!pinvouSharedtauriMainN99856Cache) pinvouSharedtauriMainN99856Cache = window.PinvouBridgeShared.create("tauriMain:99856", { pe, addChatItem, bt });
  return pinvouSharedtauriMainN99856Cache;
}


    // 卡牌事件按 pos 插回原位(pos=事件发生时的 messages 数)。让重载历史不割裂。
    const pe = Array.isArray(state.personaEvents) ? state.personaEvents : [];
function emitPersonaAt(atOrAfter, isTail) { return pinvouSharedtauriMainN99856().emitPersonaAt(atOrAfter, isTail); }
    // 重放主体在 shared/bridge-shared-helpers.js 的 rerenderFromMessagesCore；
    // 以下为 desktop lane 的差异 hooks（steer 标记 / toolMeta 重建-清理策略 /
    // careful_blocked 卡形状 / 未决工具卡终态 sweep）。
    return pinvouSharedtauriMain().rerenderFromMessagesCore({
      itemIdSeq: { get value() { return itemIdSeq; }, set value(v) { itemIdSeq = v; } },
      toolMeta: { get value() { return toolMeta; }, set value(v) { toolMeta = v; } },
      emitPersonaAt,
      userMessageDisplayText,
      updateToolItem,
      PLAN_TOOLS,
      renderMarkdown,
      // A mid-turn steer injection is no admission (no timing record):
      // the conversation projection must not let it consume a lifecycle
      // record (phantom "interrupted"). New sessions mark it via the
      // steered-messages sidecar (pos + text verified); the envelope
      // check stays as the fallback for pre-alignment persisted sessions.
      markSteered: function (uitem2, mi, utext, blocks) {
        if (isSteeredMessagePos(mi, utext) || (Array.isArray(blocks) ? blocks : []).some(function (b) {
          const t = String(b && b.type === "text" ? b.text : "").trim();
          return (t.indexOf("<turn_meta>") === 0 && t.endsWith("</turn_meta>")) || t === "<turn_meta_unchanged />";
        })) uitem2.steeredMidTurn = true;
      },
      // <context_update> 运行时消息重放后的尾随计数回种（投影层不产生
      // turn 但后端 era 口径计边界，见 bridge-shared-helpers 的计数说明）：
      // 回种到会话 buffer，composer 下一气泡据此随气泡下发。
      setRuntimeContextUpdatesPending: function (count) {
        const buffer = getBuffer(state.activeSessionId);
        if (buffer) buffer.runtimeContextUpdatesPending = count;
      },
      carefulBlockedItem: function (_c, tm, blockedMd) {
        return { type: "careful_blocked", args: tm.args, metadata: blockedMd, time: "" };
      },
      // Delete after backfill: the meta serves exactly this one
      // tool_result restoration (a late duplicate tool_end exits early
      // via toolCallAlreadyFinished); leftovers would keep historical
      // args resident in the session buffer.
      afterToolResultBackfill: function (toolUseId) { delete toolMeta[toolUseId]; },
      // Rebuild meta only for historical tool_use entries that still
      // have a tool_result pending backfill (the backfill loop above
      // deletes them right after consuming); leftovers from interrupted
      // turns with no result have no consumer and are no longer inserted.
      // live hydration exception (keepLiveToolMeta): the tool_end event
      // of an in-flight tool still needs the meta.
      rebuildToolMeta: function (b, resultById, coreOpts) {
        if (resultById[b.id] || (coreOpts && coreOpts.keepLiveToolMeta)) {
          toolMeta[b.id] = { name: b.name, args: b.input };
        }
      },
      // Replay-time terminal ratchet (parity with the codex native lane): a
      // tool_use that never got a matching tool_result in the persisted
      // transcript is an interrupted in-flight call — it can never complete
      // after reload, so settle it as failed instead of leaving an eternal
      // "running" card (a live spawn row would then pulse forever through the
      // swarm aggregation). Skipped while the session is mid-turn: pending
      // cards then belong to the live turn and are settled by its own events;
      // background shells keep running across turns and are excluded; so are
      // synthetic shell-snapshot cards ("shell-task:" ids never pair with a
      // tool_use id, and their job may still be running — the terminal poll
      // settles them itself from the snapshot).
      sweepUnsettledTools: function (resultById) {
        if (!state.busy) {
          for (const item of state.chatItems) {
            const unsettled = item && item.type === "tool" && item.toolId && item.background !== true
              && item.shellSnapshot !== true
              && (item.state === "pending" || item.state === "running") && !resultById[item.toolId];
            if (!unsettled) continue;
            item.success = false;
            item.state = "failed";
          }
        }
      },
    }, opts);
  }
  const terminalFeature = installBridgeFeature("terminal", { state, notify, invoke, bt, runSyncOnSession, addChatItem });
  const updateToolItem = terminalFeature.updateToolItem;
  const isShellExecutionTool = terminalFeature.isShellExecutionTool;
  const mentionsShellTool = terminalFeature.mentionsShellTool;
  const scheduleShellPoll = terminalFeature.scheduleShellPoll;
  const scheduleShellNotify = terminalFeature.scheduleShellNotify;
  const markBackgroundToolItem = terminalFeature.markBackgroundToolItem;
  const finishBackgroundToolItem = terminalFeature.finishBackgroundToolItem;
  const appendToolItemOutput = terminalFeature.appendToolItemOutput;
  // 找最后一条匹配的 chat item（用于卡片状态机更新）
function patchLastItem(pred, patch) { return pinvouSharedtauriMain().patchLastItem(pred, patch); }
  // 是否已存在未处理（未 resolved）的某类型卡片 —— 防重复插入
function hasUnresolvedItem(type) { return pinvouSharedtauriMain().hasUnresolvedItem(type); }

  // ── Plan markdown 拼接（accept 时发给后端，与 main.js 对齐）────────
function composePlanMarkdown(snapshots) { return pinvouSharedtauriMain().composePlanMarkdown(snapshots); }

  async function cancelShellTask(sessionId, taskId) {
    if (!sessionId || !taskId) throw new Error("Missing shell task identity");
    try {
      await invoke("cancel_shell_task", { sessionId, taskId });
    } finally {
      // 取消成功与否都要拉一次 shell 轮询：后台任务的轮询循环可能已因预算
      // 耗尽而停摆，shell 管理器不发事件，没有这次主动 poll 卡片会一直停在
      // "运行中"（web 双子保持同一形态）。
      scheduleShellPoll(sessionId, true);
    }
  }

  const chatEventsFeature = installBridgeFeature("chat-events", {
    onSessionDeleted,
    state, listen, invoke, turnUsageDirty,
    sessionStates, renderMarkdown, bt,
    notify, onSessionEvent, runSyncOnSession,
    // Live suppression probe for scheduleStreamNotify: inside a background
    // working set the immediate first-delta notify is suppressed, so the
    // stream scheduler must fall through to its bounded frame instead.
    // r12 P2-2：谓词必须与 notify() 的真实短路条件一致（suppressNotify ||
    // startupNotificationBatching）——启动批处理窗内 notify 不发布。
    // r13 P2-2 更正：合并帧 publish() 腿的盖章也按发射时刻本谓词分流
    // （抑制→markThrottled / 否则→markDispatched），不是「批处理结束后
    // 随首次真实发布落章」——窗内每个周期的 publish 腿在 immediateNotify
    // 丢弃后自行分流，与直发臂同构。
    isNotifySuppressed: function () { return suppressNotify || startupNotificationBatching; },
    recordAuthoritySyncDiagnostic,
    authoritySyncBufferSnapshot,
    // 与历史重载路径共用同一信封判定（userMessageDisplayText 的 isInternalRuntimeEnvelopeText），
    // 避免 live/restore 两处守卫实现漂移。
    isInternalRuntimeUserMessage: isInternalRuntimeEnvelopeText,
    applyAuthoritativeModeState,
    addChatItem, addSystemItem,
    addAuthoritySyncNotice, timeStr,
    toolCallAlreadyStarted,
    toolCallAlreadyFinished,
    hasChatItemForTool,
    flushPendingTextBlock,
    // 壳化（#701 T0-c）：chat-events 域流式通知簇委托 helpers 后的共享依赖。
    autoCreateScheduledTaskDraft: function (...args) { return autoCreateScheduledTaskDraft(...args); },
    flushAssistantMessageToHistory,
    resetPendingAssistant, flushQueued,
    isBusyFor, doSendFor,
    settleSteerCommitted,
    settleSteerDropped,
    captureSteerPositions,
    recordSteeredMessages,
    ensureSessionBufferLoaded,
    getBuffer, markRemoteTurn,
    reconcileRemoteTurn, saveWorkingSetTo,
    hydratedMessageKey,
    thinkingTool: function (...args) { return thinkingTool(...args); },
    thinkingIdle: function (...args) { return thinkingIdle(...args); },
    startThinking: function (...args) { return startThinking(...args); },
    stopThinking: function (...args) { return stopThinking(...args); },
    userMessageDisplayText,
    scheduleScheduledRunRefresh,
    handleMemoryWrite: function (...args) { return handleMemoryWrite(...args); },
    isPresentArtifactTool,
    artifactPathFromToolOutput,
    shouldUseToolOutputAsArtifact,
    presentArtifactAbsPath,
    extractArtifactPaths, fileMutationAction,
    markTurnDirtyArtifact,
    trackArtifact, untrackArtifact,
    findPresentedArtifact, isDeliverable,
    noteArtifactChange,
    persistMessagesFor,
    composePlanMarkdown,
    refreshHistoryList,
    isShellExecutionTool,
    mentionsShellTool,
    scheduleShellPoll,
    appendToolItemOutput,
    scheduleShellNotify,
    markBackgroundToolItem,
    patchLastItem,
    updatePresentedArtifact,
    updateToolItem,
    basename,
    hasUnresolvedItem,
    finishBackgroundToolItem,
    safeConsoleInfo,
    isScheduledRunSession,
    markScheduledInitialTurnTerminal,
    isAbsPath, normalizedPath,
    addOrMergePruneCompaction,
    toolResultDisplayContent,
    get currentStreamText() { return currentStreamText; },
    set currentStreamText(value) { currentStreamText = value; },
    get currentStreamId() { return currentStreamId; },
    set currentStreamId(value) { currentStreamId = value; },
    get pendingAssistantText() { return pendingAssistantText; },
    set pendingAssistantText(value) { pendingAssistantText = value; },
    get pendingAssistantBlocks() { return pendingAssistantBlocks; },
    set pendingAssistantBlocks(value) { pendingAssistantBlocks = value; },
    get itemIdSeq() { return itemIdSeq; },
    set itemIdSeq(value) { itemIdSeq = value; },
    get toolMeta() { return toolMeta; },
    set toolMeta(value) { toolMeta = value; },
  });
  refreshActiveStreamRender = chatEventsFeature.refreshActiveStreamRender;

  const monitorFeature = installBridgeFeature("monitor", { state, notify, invoke, bt, safeConsoleInfo, sessionStates });
  const startMonitorPolling = monitorFeature.startMonitorPolling;
  const stopMonitorPolling = monitorFeature.stopMonitorPolling;
  const clearMonitorStats = monitorFeature.clearMonitorStats;
  const pollBackendStatus = monitorFeature.pollBackendStatus;
  const settingsFeature = installBridgeFeature("settings", { state, notify, invoke, listen });
  const loadSettings = settingsFeature.loadSettings;
  const loadSelectedPet = settingsFeature.loadSelectedPet;
  const setSelectedPet = settingsFeature.setSelectedPet;
  const loadEffectiveModelConfig = settingsFeature.loadEffectiveModelConfig;
  const saveSettings = settingsFeature.saveSettings;
  const saveSearchSettings = settingsFeature.saveSearchSettings;
  const saveSearchSettingsAndRestart = settingsFeature.saveSearchSettingsAndRestart;
  const submitFeedback = settingsFeature.submitFeedback;
  const discoverLocalVllm = settingsFeature.discoverLocalVllm;
  const loadModels = settingsFeature.loadModels; // startup loader (init); not on the facade
  const saveModel = settingsFeature.saveModel;
  // r12 review P2: the superseded verdict's live-evidence getter — exposed
  // on the models facade for the SettingsView mirror effect (generation
  // release of superseded bookings).
  const readPublishedModelsEvidence = settingsFeature.readPublishedModelsEvidence;
  const readLastSuccessfulModelsEvidence = settingsFeature.readLastSuccessfulModelsEvidence;
  const readModelsReadGeneration = settingsFeature.readModelsReadGeneration;
  // Batch add-all post-loop refresh (round-1 review M9): one reload burst for
  // up to 100 deferred saves instead of three loaders per row.
  const reloadSavedModels = settingsFeature.reloadSavedModels;
  const revealModelApiKey = settingsFeature.revealModelApiKey;
  const deleteModel = settingsFeature.deleteModel;
  const setActiveModel = settingsFeature.setActiveModel;
  const loadSessionModel = settingsFeature.loadSessionModel;
  const switchModel = settingsFeature.switchModel;
  const testModelConnection = settingsFeature.testModelConnection;
  const getImageInputCapability = settingsFeature.getImageInputCapability;
  const testImageInputCapability = settingsFeature.testImageInputCapability;
  const probeEndpointModels = settingsFeature.probeEndpointModels;
  const probeLocalServerKind = settingsFeature.probeLocalServerKind;
  // Dedicated global-shortcut command (update_settings is never used);
  // Rust exclusively owns persistence and registration.
  const setGlobalShortcutConfig = settingsFeature.setGlobalShortcutConfig;
  const setBuiltinFeatureEnabled = settingsFeature.setBuiltinFeatureEnabled;
  const listBuiltinFeatures = settingsFeature.listBuiltinFeatures;

  const interactionFeature = installBridgeFeature("interaction", {
    state, invoke, notify, bt,
    addSystemItem, addAuthoritySyncNotice,
    addChatItem, timeStr,
    runSyncOnSession,
    // Approval-replay primitive owned by the sessions cluster (review item
    // 4): the decideApproval failure reconcile re-runs the same replay the
    // session-switch path uses (dedup + tombstones + terminal fence), so a
    // card cleared by a mid-decision reload is restored by the same
    // idempotent implementation.
    replayPendingApprovals: sessionsFeature.replayPendingApprovals,
    modeStateEpochs, bumpModeStateEpoch,
    applyAuthoritativeModeState,
    currentDraftModeState,
    flushAssistantMessageToHistory,
    resetPendingAssistant,
    rerenderFromMessages,
    turnUsageDirty,
    sendMessage,
    sendMessageToSession,
    getBuffer,
    reconcileRemoteTurn,
    isBusyFor,
    markRemoteTurn,
    userMessageDisplayText,
    recordAuthoritySyncDiagnostic,
    authoritySyncBufferSnapshot,
    get currentStreamText() { return currentStreamText; },
    set currentStreamText(value) { currentStreamText = value; },
    get currentStreamId() { return currentStreamId; },
    set currentStreamId(value) { currentStreamId = value; },
    get itemIdSeq() { return itemIdSeq; },
    set itemIdSeq(value) { itemIdSeq = value; },
  });
  const refreshSuperPerm = interactionFeature.refreshSuperPerm;
  const toggleSuperPerm = interactionFeature.toggleSuperPerm;
  const syncModeState = interactionFeature.syncModeState;
  const patchItemById = interactionFeature.patchItemById;
  const runOnSession = interactionFeature.runOnSession;
  const patchItemByIdFor = interactionFeature.patchItemByIdFor;
  const startThinking = interactionFeature.startThinking;
  const thinkingTool = interactionFeature.thinkingTool;
  const thinkingIdle = interactionFeature.thinkingIdle;
  const stopThinking = interactionFeature.stopThinking;
  const acceptPlan = interactionFeature.acceptPlan;
  const discardPlan = interactionFeature.discardPlan;
  const exitPlanToYolo = interactionFeature.exitPlanToYolo;
  const setPlanModeNext = interactionFeature.setPlanModeNext;
  // tri-mode M1: draft-state three-mode switches uniformly write the lane global default (called directly by ChatView's draft branch)
  const setDraftMode = interactionFeature.setDraftMode;
  const setModeLane = interactionFeature.setModeLane;
  const refreshModeDefaults = interactionFeature.refreshModeDefaults;
  const getCodePermissionPrefs = interactionFeature.getCodePermissionPrefs;
  const confirmCodeYolo = interactionFeature.confirmCodeYolo;
  const setMultiAgentMode = interactionFeature.setMultiAgentMode;
  const planStuckReplan = interactionFeature.planStuckReplan;
  const planStuckGo = interactionFeature.planStuckGo;
  // tri-mode safety model (plan/auto/yolo + per-session guardrail ask + approval cards)
  const planStuckGoAuto = interactionFeature.planStuckGoAuto;
  const setSessionMode = interactionFeature.setSessionMode;
  const setAskOnGuardrail = interactionFeature.setAskOnGuardrail;
  const decideApproval = interactionFeature.decideApproval;
  const getPendingApprovals = interactionFeature.getPendingApprovals;
  const submitUserInput = interactionFeature.submitUserInput;
  const cancelUserInput = interactionFeature.cancelUserInput;
  const editLastTurn = interactionFeature.editLastTurn;
  const compactNow = interactionFeature.compactNow;

  const memoryFeature = installBridgeFeature("memory", { state, notify, invoke, bt, addSystemItem, runSyncOnSession, patchItemById, patchItemByIdFor, runOnSession, addChatItem, timeStr , get itemIdSeq() { return itemIdSeq; }, set itemIdSeq(value) { itemIdSeq = value; } });
  const handleMemoryWrite = memoryFeature.handleMemoryWrite;
  const loadMemoryOverview = memoryFeature.loadMemoryOverview;
  const saveMemoryProfilePatch = memoryFeature.saveMemoryProfilePatch;
  const updateMemoryItem = memoryFeature.updateMemoryItem;
  const deleteMemoryItem = memoryFeature.deleteMemoryItem;
  const confirmMemoryCandidate = memoryFeature.confirmMemoryCandidate;
  const ignoreMemoryCandidate = memoryFeature.ignoreMemoryCandidate;
  const neverMemoryCandidate = memoryFeature.neverMemoryCandidate;
  const organizeMemory = memoryFeature.organizeMemory;
  const loadOrganizeHistory = memoryFeature.loadOrganizeHistory;
  const artifactsFeature = installBridgeFeature("artifacts", { state, notify, invoke, bt, addSystemItem, dialogOpen, basename, isDeliverable, isAbsPath, sessionStates, discardManagedAttachment });
  const artifactInfo = artifactsFeature.artifactInfo;
  const readArtifactText = artifactsFeature.readArtifactText;
  const writeArtifactText = artifactsFeature.writeArtifactText;
  const readArtifactImageB64 = artifactsFeature.readArtifactImageB64;
  const readArtifactThumbnail = artifactsFeature.readArtifactThumbnail;
  const renderArtifactVisual = artifactsFeature.renderArtifactVisual;
  const openContainingFolder = artifactsFeature.openContainingFolder;
  const revealSessionFolder = artifactsFeature.revealSessionFolder;
  const openScheduledTaskFolder = artifactsFeature.openScheduledTaskFolder;
  const openArtifactExternal = artifactsFeature.openArtifactExternal;
  const downloadArtifact = artifactsFeature.downloadArtifact;
  const listDeliverableIndex = artifactsFeature.listDeliverableIndex;
  const openUserExternalUrl = artifactsFeature.openUserExternalUrl;
  const addAttachmentByPath = artifactsFeature.addAttachmentByPath;
  const addPasteImage = artifactsFeature.addPasteImage;
  const addPasteImageFromClipboard = artifactsFeature.addPasteImageFromClipboard;
  const removeAttachment = artifactsFeature.removeAttachment;
  const pickAndAttach = artifactsFeature.pickAndAttach;
  const uploadDeviceFiles = artifactsFeature.uploadDeviceFiles;
  const adoptManagedAttachments = artifactsFeature.adoptManagedAttachments;
  const resolveConversationAttachment = artifactsFeature.resolveConversationAttachment;
  const openConversationAttachment = artifactsFeature.openConversationAttachment;
  const revealConversationAttachment = artifactsFeature.revealConversationAttachment;
  const personasFeature = installBridgeFeature("personas", { state, sessionStates, notify, invoke, listen, bt, isDefaultChatTitle, addSystemItem, addChatItem, timeStr, ensureSession, runOnSession, personaPlaceholderTitles , get itemIdSeq() { return itemIdSeq; }, set itemIdSeq(value) { itemIdSeq = value; } });
  const loadPersonas = personasFeature.loadPersonas;
  const getPersonas = personasFeature.getPersonas;
  const createPersona = personasFeature.createPersona;
  const updatePersona = personasFeature.updatePersona;
  const deletePersona = personasFeature.deletePersona;
  const equipPersona = personasFeature.equipPersona;
  const postCardCreatorIntro = personasFeature.postCardCreatorIntro;
  const unequipPersona = personasFeature.unequipPersona;
  const syncActivePersona = personasFeature.syncActivePersona;
  const mountCollection = personasFeature.mountCollection;
  const setCollectionEnabled = personasFeature.setCollectionEnabled;
  const removeCollection = personasFeature.removeCollection;
  const unmountCollection = personasFeature.unmountCollection;
  const mountRemoteCollection = personasFeature.mountRemoteCollection;
  const setRemoteCollectionEnabled = personasFeature.setRemoteCollectionEnabled;
  const removeRemoteCollection = personasFeature.removeRemoteCollection;
  const syncMountedCollection = personasFeature.syncMountedCollection;
  const updaterFeature = installBridgeFeature("updater", { state, notify, invoke, listen });
  const loadAppVersion = updaterFeature.loadAppVersion;
  const checkForUpdateSilently = updaterFeature.checkForUpdateSilently;
  const checkForUpdate = updaterFeature.checkForUpdate;
  const downloadAndInstallUpdate = updaterFeature.downloadAndInstallUpdate;
  const cancelUpdate = updaterFeature.cancelUpdate;
  const restartApp = updaterFeature.restartApp;
  const reportPendingUpdateResult = updaterFeature.reportPendingUpdateResult;
  const remoteControlFeature = installBridgeFeature("remote-control", {
    state,
    notify,
    invoke,
    listen,
    bt,
  });
  // 撕离窗口不是权威主 WebView，不注册桌面 RPC 代理。
  if (!isDetachedWindow) {
    Promise.resolve(remoteControlFeature.startDesktopProxy()).catch(function (error) {
      console.error("[WebAccess] desktop proxy startup failed", error);
    });
  }
  const refreshRemoteControlStatus = remoteControlFeature.refreshRemoteControlStatus;
  const startRemoteControl = remoteControlFeature.startRemoteControl;
  const stopRemoteControl = remoteControlFeature.stopRemoteControl;
  const refreshRemoteControlQr = remoteControlFeature.refreshRemoteControlQr;
  const revokeRemoteHostWorkspace = remoteControlFeature.revokeRemoteHostWorkspace;
  const dependenciesFeature = installBridgeFeature("dependencies", { state, notify, invoke, listen, bt });
  const checkDependencies = dependenciesFeature.checkDependencies;
  const installDependencies = dependenciesFeature.installDependencies;
  const voiceFeature = installBridgeFeature("voice", { state, notify, invoke, bt });
  const startVoiceInput = voiceFeature.startVoiceInput;
  const installVoiceAsr = voiceFeature.installVoiceAsr;
  const cancelVoiceAsrSetup = voiceFeature.cancelVoiceAsrSetup;
  const closeVoiceAsrSetup = voiceFeature.closeVoiceAsrSetup;
  const cancelVoiceInput = voiceFeature.cancelVoiceInput;
  const clearVoiceInput = voiceFeature.clearVoiceInput;
  const setVoiceShortcutEnabled = voiceFeature.setVoiceShortcutEnabled;
  const syncVoiceShortcutRecording = voiceFeature.syncVoiceShortcutRecording;
  const abandonVoiceResult = voiceFeature.abandonVoiceResult;
  const appendVoiceText = voiceFeature.appendVoiceText;
  const knowledgeModelFeature = installBridgeFeature("knowledge-model", { state, notify, invoke, listen });
  const downloadKbModel = knowledgeModelFeature.downloadKbModel;
  const cancelKbModel = knowledgeModelFeature.cancelKbModel;

  const projectsFeature = installBridgeFeature("projects", { state, notify, invoke, listen });
  const loadProjects = projectsFeature.loadProjects;
  const createProject = projectsFeature.createProject;
  const renameProject = projectsFeature.renameProject;
  const deleteProject = projectsFeature.deleteProject;
  const moveSessionToProject = projectsFeature.moveSessionToProject;
  const rebindWorkspaceRoot = projectsFeature.rebindWorkspaceRoot;
  const ensureFolderProjects = projectsFeature.ensureFolderProjects;
  const updateProjectRoots = projectsFeature.updateProjectRoots;
  const setPrimaryRoot = projectsFeature.setPrimaryRoot;
  const setNeverMaterialize = projectsFeature.setNeverMaterialize;
  const alignSessionToProject = projectsFeature.alignSessionToProject;

  const multiAgentFeature = installBridgeFeature("multiagent", { state, notify, invoke, listen });
  const listMultiAgentSubagents = multiAgentFeature.listSubagentTranscripts;
  const readMultiAgentSubagent = multiAgentFeature.readSubagentTranscript;
  const computerUseFeature = installBridgeFeature("computer_use", { state, notify, invoke, listen });
  async function pickFiles() {
    if (!dialogOpen) return [];
    const selected = await dialogOpen({ multiple: true });
    if (!selected) return [];
    return Array.isArray(selected) ? selected : [selected];
  }
  // Every directory channel below owns its own dialog options (multiplicity +
  // channel-matching title) and its own return shape, so there is no shared
  // scaffold to hoist: pickFolders is the knowledge-base multi-select that
  // normalizes to an array, the single-select channels return one path or null.
  async function pickFolders() {
    if (!dialogOpen) return [];
    const selected = await dialogOpen({ directory: true, multiple: true, title: bt("kbPickFolderTitle") });
    if (!selected) return [];
    return Array.isArray(selected) ? selected : [selected];
  }
  // Dedicated picker for directory rebind (broken-link repair): single
  // selection with a title that matches the rebind semantics — it used to
  // borrow the knowledge-base multi-select import picker, whose title did not
  // match the "only picked[0] is used" behavior (review #463 Minor 6).
  async function pickRebindFolder() {
    if (!dialogOpen) return null;
    const selected = await dialogOpen({ directory: true, multiple: false, title: bt("rebindPickFolderTitle") });
    if (!selected) return null;
    return Array.isArray(selected) ? (selected[0] || null) : selected;
  }
  // Round-35 M4: the two workspace channels used pickFolders — the
  // knowledge-base MULTI-select import dialog — and kept picked[0] only,
  // silently discarding the rest of a multi-selection (#463 Minor-6's
  // defect class reintroduced). Dedicated single-select pickers with
  // channel-matching titles.
  async function pickManageFolder() {
    if (!dialogOpen) return null;
    const selected = await dialogOpen({ directory: true, multiple: false, title: bt("manageAddFolderTitle") });
    if (!selected) return null;
    return Array.isArray(selected) ? (selected[0] || null) : selected;
  }
  async function pickWorkspaceFolder() {
    if (!dialogOpen) return null;
    const selected = await dialogOpen({ directory: true, multiple: false, title: bt("workspacePickFolderTitle") });
    if (!selected) return null;
    return Array.isArray(selected) ? (selected[0] || null) : selected;
  }
  async function pickFeedbackFiles() {
    if (!dialogOpen) return [];
    const selected = await dialogOpen({
      multiple: true,
      filters: [{ name: bt("fileMediaFilterName"), extensions: ["png", "jpg", "jpeg", "gif", "webp", "mp4", "mov", "webm"] }],
    });
    if (!selected) return [];
    return Array.isArray(selected) ? selected : [selected];
  }
  // ── Init ─────────────────────────────────────────────────────────
  async function init(options) {
    if (options && options.uiDictionary) uiDictionary = options.uiDictionary;
    if (initPromise) return initPromise;
    initPromise = (async function () {
    startupMark("bridge:init_start");
    startupNotificationBatching = true;
    let initFailure;
    try {
    // Populate the global Scheduled unread summary without requiring the user
    // to visit the Scheduled page first. This stays off the startup critical path.
    if (!isDetachedWindow) {
      loadScheduledTasks().catch(function () {}).then(function () {
        loadScheduledTaskRecentRuns().catch(function () {});
      });
    }
    startupMark("bridge:monitor_polling_deferred", "starts when monitor view becomes active");
    // 启动加载各自写互不重叠的状态片、彼此无数据依赖(每个 loader 自吞 invoke
    // 错误并落兜底值),串行 await 只会把 8 个 loader 的 IPC 往返叠进首屏延迟
    // (refreshHistoryList 含 2 次 invoke,实际 9 次往返)——并行后往返宽度收敛
    // 为 1。分离会话绑定与 enterDraft 必须等本组完成后再走。
    const needsSessionRuntime = !isDetachedWindow || detachedWindowKind === "session";
    const parallelLoads = [
      startupAwait("bridge:load_platform_capabilities", loadPlatformCapabilities),
      startupAwait("bridge:load_settings", loadSettings),
      startupAwait("bridge:load_selected_pet", loadSelectedPet),
      startupAwait("bridge:load_effective_model", loadEffectiveModelConfig),
      startupAwait("bridge:load_app_version", loadAppVersion),
      startupAwait("bridge:load_models", loadModels),
      startupAwait("bridge:refresh_history", refreshHistoryList)
    ];
    if (needsSessionRuntime) {
      parallelLoads.push(startupAwait("bridge:refresh_super_permission", refreshSuperPerm));
    }
    await Promise.all(parallelLoads);
    // 分离会话必须在同一初始化链内绑定目标 id。此前 DetachedShell 的独立 effect
    // 会与这里的 enterDraft() 并发，慢初始化时已加载的原会话会被重置成空白草稿。
    if (isDetachedWindow && detachedWindowKind === "session" && detachedWindowSessionId) {
      await startupAwait("bridge:detached_session", function () {
        return switchToSession(detachedWindowSessionId);
      });
    } else {
      enterDraft(); // 主窗口及非会话分离视图使用本窗口自己的空白工作集
      startupMark("bridge:draft_entered");
    }
    if (needsSessionRuntime) {
      // The per-lane global defaults (work/code) are the source of truth
      // for the draft-state mode chip; fetched at startup.
      startupAwait("bridge:refresh_mode_defaults", refreshModeDefaults);
    }
    if (!isDetachedWindow || detachedWindowKind === "session" || detachedWindowKind === "cardpool") {
      loadPersonas(); // 会话和卡池需要本窗口自己的卡牌投影，fire-and-forget
      startupMark("bridge:personas_load_started");
    }
    if (needsSessionRuntime) {
      pollBackendStatus();
      setInterval(pollBackendStatus, 10000);
    }
    if (!isDetachedWindow) {
      reportPendingUpdateResult(); // Windows OTA 升级后反馈,失败保留记录下次再试
      checkForUpdateSilently(); // fire-and-forget,不阻塞启动
    }
    startupMark("bridge:background_checks_started");
    if (!isDetachedWindow) refreshRemoteControlStatus(); // 权威主窗口独占桌面 Web 代理状态
    } catch (initError) {
      initFailure = initError;
    } finally {
      startupNotificationBatching = false;
    }
    // Publish the coherent startup snapshot outside the finally: notify()
    // rethrows subscriber-callback errors, and a throw from inside a finally
    // would replace the in-flight init error. The failure path still gets its
    // publish, but only the real init error propagates; on the success path a
    // publish failure fails init exactly as before. This sync section cannot
    // interleave with other notifies between the flag reset and the publish.
    try {
      notify();
    } catch (notifyError) {
      if (!initFailure) throw notifyError;
    }
    if (initFailure) throw initFailure;
    startupMark("bridge:init_done");
    if (window.__PINVOU_STARTUP__) window.__PINVOU_STARTUP__.flush();
    })();
    return initPromise;
  }


  // ── Expose API ───────────────────────────────────────────────────
  window.TauriBridge = {
    available: true,
    lifecycle: { init },
    state: {
      get: snapshotStateSlice,
      getMany: snapshotStateSlices,
      subscribe: subscribeStateSlice,
      subscribeMany: subscribeStateSlices,
    },
    platform: {
      refreshConnectorAuthGates,
      loadPlatformCapabilities,
    },
    chat: {
      sendMessage,
      sendMessageToSession,
      getComposerDraft,
      setComposerDraft,
      retryFirstTurn,
      prefillComposer,
      restoreTaskDraft: chatFeature.restoreTaskDraft,
      removeQueued,
      prioritizeQueued,
      editQueued,
      steer,
      interruptAndSend,
      interruptAndSendQueued,
      cancelGeneration,
      cancelShellTask,
    },
    auxChat: {
      ensure: auxChatFeature.ensure,
      send: auxChatFeature.send,
      snapshot: auxChatFeature.snapshot,
      reset: auxChatFeature.reset,
    },
    voice: {
      startVoiceInput,
      installVoiceAsr,
      cancelVoiceAsrSetup,
      closeVoiceAsrSetup,
      cancelVoiceInput,
      clearVoiceInput,
      setVoiceShortcutEnabled,
      syncVoiceShortcutRecording,
      abandonVoiceResult,
      getVoiceOperationId: voiceFeature.getVoiceOperationId,
      hasVoiceSubmissionPending: voiceFeature.hasVoiceSubmissionPending,
      beginVoiceSubmission: voiceFeature.beginVoiceSubmission,
      completeVoiceSubmission: voiceFeature.completeVoiceSubmission,
      dismissVoiceInput: voiceFeature.dismissVoiceInput,
      appendVoiceText,
    },
    knowledge: {
      loadKnowledgeEmbedderAfterFirstFrame,
      downloadKbModel,
      cancelKbModel,
      mountCollection,
      setCollectionEnabled,
      removeCollection,
      unmountCollection,
      mountRemoteCollection,
      setRemoteCollectionEnabled,
      removeRemoteCollection,
      listCollections: function () { return invoke("kb_collection_list"); },
      kbModelStatus: function () { return invoke("kb_model_status"); },
    },
    scheduled: {
      loadScheduledTasks,
      loadScheduledTaskRecentRuns,
      selectScheduledTask,
      refreshScheduledTaskData,
      dismissScheduledTaskError,
      createScheduledTask,
      updateScheduledTask,
      pauseScheduledTask,
      resumeScheduledTask,
      deleteScheduledTask,
      runScheduledTaskNow,
      startScheduledTaskChat,
      openScheduledRunChat,
      exitScheduledRunChat,
    },
    sessions: {
      createNewSession,
      materializeSession,
      switchToSession,
      deleteSession,
      renameSession,
      toggleSessionPinned,
      archiveSession,
      restoreArchivedSession,
      exportSessionArchive,
      // session:deleted subscription (see applyDeletedSession): the one
      // deletion path feature code can observe per id — list_sessions
      // excludes code-mode sessions, so slice-diffing alone misses them.
      onSessionDeleted,
      // Draft-state working directory selection (desktop only: system directory
      // dialog + the create_session workspacePath parameter; the web side has no
      // such channel, the UI guards on method existence).
      setDraftWorkspace,
      pickDraftWorkspace,
      // Recents-list recorder for the single-entry picker path (the system
      // dialog lane records inside pickDraftWorkspace itself; review #484
      // round-18 M3).
      rememberDraftWorkspaceRecent,
      // Pre-grant notice mode for the chat lane's workspace surfaces (the
      // posture the draft takes once the pick binds; review #484 round-11 M6).
      boundDraftMode,
      // Working directory binding query for materialized sessions (bound
      // sessions share the code mode's safety posture; web/remote sessions have
      // no binding concept, stub returns null).
      getSessionWorkspaceBinding,
    },
    projects: {
      loadProjects,
      createProject,
      renameProject,
      deleteProject,
      moveSessionToProject,
      rebindWorkspaceRoot,
      ensureFolderProjects,
      updateProjectRoots,
      setPrimaryRoot,
      setNeverMaterialize,
      alignSessionToProject,
    },
    monitor: {
      startMonitorPolling,
      stopMonitorPolling,
      clearMonitorStats,
    },
    settings: {
      setSelectedPet,
      saveSettings,
      saveSearchSettings,
      saveSearchSettingsAndRestart,
      setGlobalShortcutConfig,
      listBuiltinFeatures,
      setBuiltinFeatureEnabled,
    },
    feedback: {
      submitFeedback,
    },
    vllm: {
      discoverLocalVllm,
    },
    models: {
      saveModel,
      readLastSuccessfulModelsEvidence,
      readModelsReadGeneration,
      readPublishedModelsEvidence,
      reloadSavedModels,
      revealModelApiKey,
      deleteModel,
      setActiveModel,
      loadSessionModel,
      switchModel,
      testModelConnection,
      getImageInputCapability,
      testImageInputCapability,
      probeEndpointModels,
      probeLocalServerKind,
    },
    interaction: { toggleSuperPerm,
      // Authoritative modeState read (exposed after review P1: main.jsx
      // pulls a fresh value when switching back from the code page to
      // work/design, so ChatView does not mount with a stale modeState)
    syncModeState,
      // Plan/YOLO
    acceptPlan,
    discardPlan,
    exitPlanToYolo,
    setPlanModeNext,
    // tri-mode M1: draft-state three-mode switches uniformly go through the lane global default (ChatView draft branch)
    setDraftMode,
    setModeLane,
    refreshModeDefaults,
      // One-shot YOLO confirmation gate for bound-workspace sessions (same
      // source of truth as the code mode)
    getCodePermissionPrefs,
    confirmCodeYolo,
    setMultiAgentMode,
    planStuckReplan,
    planStuckGo,
    planStuckGoAuto,
    setSessionMode,
    setAskOnGuardrail,
    decideApproval,
    getPendingApprovals,
    // 用户交互
    submitUserInput,
    cancelUserInput,
    summonPinvou,
    inspectPinvou,
    resolvePinvouReview,
    dismissPinvouReview,
    // 编辑/压缩
    editLastTurn,
    compactNow,
    },
    rendering: { renderMarkdown },
    remoteControl: {
      startRemoteControl,
      stopRemoteControl,
      refreshRemoteControlQr,
      refreshRemoteControlStatus,
      revokeRemoteHostWorkspace,
    },
    artifacts: {
      artifactInfo,
      readArtifactText,
      writeArtifactText,
      readArtifactImageB64,
      readArtifactThumbnail,
      renderArtifactVisual,
      openContainingFolder,
      revealSessionFolder,
      openScheduledTaskFolder,
      openArtifactExternal,
      downloadArtifact,
      listDeliverableIndex,
      openUserExternalUrl,
    },
    attachments: {
      addAttachmentByPath,
      addPasteImage,
      addPasteImageFromClipboard,
      notifyPasteRejected: artifactsFeature.notifyPasteRejected,
      removeAttachment,
      pickAndAttach,
      uploadDeviceFiles,
      resolveConversationAttachment,
      openConversationAttachment,
      revealConversationAttachment,
    },
    multiAgent: {
      listSubagentTranscripts: listMultiAgentSubagents,
      readSubagentTranscript: readMultiAgentSubagent,
    },
    computerUse: {
      refreshStatus: computerUseFeature.refreshStatus,
      grant: computerUseFeature.grant,
      revoke: computerUseFeature.revoke,
      stop: computerUseFeature.stop,
      confirm: computerUseFeature.confirm,
      deny: computerUseFeature.deny,
      setEnabled: computerUseFeature.setEnabled,
      setVirtualDisplayPreference: computerUseFeature.setVirtualDisplayPreference,
      requestPermissions: computerUseFeature.requestPermissions,
      permissionStatus: computerUseFeature.permissionStatus,
    },
    files: {
      pickFiles,
      pickFolders,
      pickManageFolder,
      pickWorkspaceFolder,
      pickRebindFolder,
      pickFeedbackFiles,
    },
    personas: {
      loadPersonas,
      getPersonas,
      readPersonaBody: function (id) { return invoke("read_persona_body", { personaId: id }); },
      equipPersona,
      unequipPersona,
      postCardCreatorIntro,
      createPersona,
      updatePersona,
      deletePersona,
    },
    memory: {
      loadMemoryOverview,
      saveMemoryProfilePatch,
      updateMemoryItem,
      deleteMemoryItem,
      confirmMemoryCandidate,
      ignoreMemoryCandidate,
      neverMemoryCandidate,
      organizeMemory,
      loadOrganizeHistory,
    },
    updater: {
      checkForUpdate,
      downloadAndInstallUpdate,
      cancelUpdate,
      restartApp,
    },
    dependencies: {
      checkDependencies,
      installDependencies,
    },
  };

  // Auto-init after DOM ready
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    setTimeout(init, 0);
  }
})();
