(function () {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim copy of a classic-script artifact; strict mode is part of the payload
  "use strict";

  // biome-ignore lint/suspicious/noAssignInExpressions: registry bootstrap of the verbatim payload; splitting the statement would diverge from the artifact
  const registry = window.__PINVOU_TAURI_BRIDGE_FEATURES__ = window.__PINVOU_TAURI_BRIDGE_FEATURES__ || {};
  registry["artifact-tracker"] = function (context) {let pinvouSharedtauriArtifactTrackerCache = null;
function pinvouSharedtauriArtifactTracker() {
  if (!pinvouSharedtauriArtifactTrackerCache) pinvouSharedtauriArtifactTrackerCache = window.PinvouBridgeShared.create("tauriArtifactTracker", { state, notify, invoke, isScheduledRunSession, DELIVERABLE_EXTS });
  return pinvouSharedtauriArtifactTrackerCache;
}


    const state = context.state;
    const invoke = context.invoke;
    const notify = context.notify;
    const isScheduledRunSession = context.isScheduledRunSession;

  // ── 产物跟踪 ─────────────────────────────────────────────────────
function basename(p) { return pinvouSharedtauriArtifactTracker().basename(p); }
function isAbsPath(p) { return pinvouSharedtauriArtifactTracker().isAbsPath(p); }
function normalizedPath(p) { return pinvouSharedtauriArtifactTracker().normalizedPath(p); }
function noteArtifactChange(path, event, sessionId) { return pinvouSharedtauriArtifactTracker().noteArtifactChange(path, event, sessionId); }
function isSharedMcpArtifactPath(path) { return pinvouSharedtauriArtifactTracker().isSharedMcpArtifactPath(path); }
function artifactBelongsToSession(path, sid) { return pinvouSharedtauriArtifactTracker().artifactBelongsToSession(path, sid); }
function filterSessionArtifacts(artifacts, sid) { return pinvouSharedtauriArtifactTracker().filterSessionArtifacts(artifacts, sid); }
function sameResolvedWorkspaceFile(fromPath, toPath, sid) { return pinvouSharedtauriArtifactTracker().sameResolvedWorkspaceFile(fromPath, toPath, sid); }
  // 「成品型」扩展名:write_file 写出这类文件即自动当成品进面板(模型常忘 present_artifact)。
  // 办公文档 + markdown 报告 + 数据表 + 图片 + 打包件都算成品(覆盖 AI 常见产出格式)。
  // 中间/草稿(.txt/.json/.xml 等)刻意不在此列 → 不进面板,避免一堆过程文件污染产物列表;
  // 这类格式若确是成品,靠模型 present_artifact 显式挂出(present 过的不受扩展名门控)。
  const DELIVERABLE_EXTS = new Set([
    "pptx", "ppt", "docx", "doc", "pdf", "html", "htm", "xlsx", "xls",
    "md", "csv", "png", "jpg", "jpeg", "svg", "gif", "webp", "zip",
  ]);

function isDeliverable(path) { return pinvouSharedtauriArtifactTracker().isDeliverable(path); }
  function trackArtifact(path) {
    if (!path) return;
    const bn = basename(path);
    for (let i = 0; i < state.artifacts.length; i++) {
      if (basename(state.artifacts[i].path) === bn) {
        // 已有同名:write_file 跟踪的是相对路径、disk watcher 推的是绝对路径——同一文件
        // 两种 path 会重复。新 path 绝对而旧的相对则用绝对替换(open 可靠),否则忽略重复。
        if (isAbsPath(path) && !isAbsPath(state.artifacts[i].path)) {
          // round-13 F-12:路径形迁移点。旧形键下的未保存 Markdown 草稿
          // 必须随换形搬到新形键(features 层的 markdown-draft-cache 经此
          // 钩子自注册;钩子缺位说明面板从未装载过、无草稿可迁),否则
          // 重挂后逐字查找漏掉旧形键——恰在草稿救援的目标场景丢草稿。
          // Ownership decision (PR #940 round-31 review P1): "same basename"
          // does not mean "same file" — the draft key migrates only when both
          // forms resolve to the same workspace file. A root-level notes.md
          // and the tracked sub/notes.md share the basename but are different
          // files; migrating would hang one file's draft on the other, and the
          // next autosave would then write wrong bytes over that file. When
          // the decision fails, fail-closed keeps the old key (a possibly
          // missed rescue, but no corrupted file). The tracking entry itself
          // keeps the existing same-basename dedupe behavior unchanged.
          if (sameResolvedWorkspaceFile(state.artifacts[i].path, path, state.activeSessionId)
            && typeof window !== "undefined" && typeof window.__PINVOU_MARKDOWN_DRAFT_REKEY__ === "function") {
            try { window.__PINVOU_MARKDOWN_DRAFT_REKEY__(state.artifacts[i].path, path); } catch { /* 草稿迁移失败不阻塞跟踪 */ }
          }
          state.artifacts[i] = { path, basename: bn };
          notify();
        }
        return;
      }
    }
    state.artifacts.push({ path, basename: bn });
    notify();
  }
function markTurnDirtyArtifact(path) { return pinvouSharedtauriArtifactTracker().markTurnDirtyArtifact(path); }
function untrackArtifact(path) { return pinvouSharedtauriArtifactTracker().untrackArtifact(path); }
  // Prefer an exact normalized path so an older card is not hidden by a newer
  // same-named artifact from another directory. Fall back to the basename for
  // persisted relative paths that must reconcile with an absolute watcher path.
function findPresentedArtifact(path) { return pinvouSharedtauriArtifactTracker().findPresentedArtifact(path); }
  // Updates an existing presentation card in place (stable id and position)
  // instead of appending a duplicate card. Returns null when the caller must
  // append a fresh card instead:
  // - no card for this basename yet, or the matching card's absolute path
  //   differs from the presented path (same-named files in different
  //   directories are distinct artifacts, never rewritten into each other);
  // - a user message is newer than the existing card with no file mutation
  //   after it: the model is answering a fresh "show it again" request, and
  //   replaying that turn must stay a visible new card.
function updatePresentedArtifact(card) { return pinvouSharedtauriArtifactTracker().updatePresentedArtifact(card); }
function sessionRecentlyRebound(sid) { return pinvouSharedtauriArtifactTracker().sessionRecentlyRebound(sid); }
function rebaseArtifactPathsForRebind(sid, paths) { return pinvouSharedtauriArtifactTracker().rebaseArtifactPathsForRebind(sid, paths); }
  // File.write / File.edit / File.patch 的 args 里提取全部产物路径。
  function extractArtifactPaths(args) { return pinvouSharedtauriArtifactTracker().extractArtifactPaths(args); }
function extractArtifactPath(args) { return pinvouSharedtauriArtifactTracker().extractArtifactPath(args); }

  // 切换 session 时对账:扫 workspace 磁盘,把实际存在、但跟踪列表里没有的文件补进来。
  // 修「文件已生成在盘上、却因 app 中途重启/跟踪遗漏而不在产物面板」(以磁盘为准)。
function reconcileArtifacts(sid) { return pinvouSharedtauriArtifactTracker().reconcileArtifacts(sid); }

function fileMutationAction(name, args) { return pinvouSharedtauriArtifactTracker().fileMutationAction(name, args); }


function isPresentArtifactTool(name) { return pinvouSharedtauriArtifactTracker().isPresentArtifactTool(name); }

  // 成品卡路径:优先用 server(present_artifact_server.py)解析并验证过的绝对路径 abs_path——
  // 模型常给相对路径,直接拿 args.path 渲染会让卡片 path 是相对,点 Open 报「path must be
  // absolute」,且模型可能重试再 present 一次出双卡。取不到 abs_path 才回退原始 path。
  // 兼容两种结果格式:直接 payload {abs_path} / MCP content 数组 {content:[{text}]} 包一层。
function parseToolResultPayload(toolResultContent) { return pinvouSharedtauriArtifactTracker().parseToolResultPayload(toolResultContent); }
function artifactPathFromToolOutput(toolResultContent) { return pinvouSharedtauriArtifactTracker().artifactPathFromToolOutput(toolResultContent); }
function shouldUseToolOutputAsArtifact(name) { return pinvouSharedtauriArtifactTracker().shouldUseToolOutputAsArtifact(name); }
function presentArtifactAbsPath(toolResultContent, fallbackPath) { return pinvouSharedtauriArtifactTracker().presentArtifactAbsPath(toolResultContent, fallbackPath); }


    return {
      basename,
      isAbsPath,
      normalizedPath,
      sessionRecentlyRebound,
      rebaseArtifactPathsForRebind,
      noteArtifactChange,
      isSharedMcpArtifactPath,
      artifactBelongsToSession,
      filterSessionArtifacts,
      isDeliverable,
      trackArtifact,
      markTurnDirtyArtifact,
      untrackArtifact,
      findPresentedArtifact,
      updatePresentedArtifact,
      reconcileArtifacts,
      extractArtifactPaths,
      extractArtifactPath,
      fileMutationAction,
      isPresentArtifactTool,
      parseToolResultPayload,
      artifactPathFromToolOutput,
      shouldUseToolOutputAsArtifact,
      presentArtifactAbsPath,
    };
  };
})();
