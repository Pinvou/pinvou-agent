import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { createPortal } from 'react-dom';
import { BookOpen, Check, ChevronLeft, Download, Globe, Package, Server, Settings, Trash2, Upload, XIcon, Zap } from '../../components/icons.jsx';
import { IosSearchField } from '../../components/IosControls.jsx';
import { EmptyState } from '../../components/EmptyState.jsx';
import { Spinner } from '../../components/Spinner.jsx';
import { ConfirmDialog } from '../../components/ConfirmDialog.jsx';
import { resolveOAuthInstallOutcome } from './oauth-marketplace-logic.js';
import { notifyComposerToolsChanged } from './tool-events.js';
import { localizeTool, mergeConfigFields, TsActionBtn, BuiltinPluginCard, tsCategories, tsSkillIconByName, tsSkillsData, tsToolsData, tsToolWelcomeData, TOOL_TYPE_GROUPS, getToolTypeGroup, TOOL_BUSINESS_GROUPS, getToolBusinessGroup } from './tool-common.jsx';
import { isBuiltinPlugin } from './builtin-plugin-logic.js';
import { uninstallErrorCopy } from './uninstall-logic.js';
import { MAX_SKILL_ZIP_BYTES, pickSkillDrop, fileToBase64 } from './skill-import-logic.js';
import { invokeTauri, isTauriAvailable, tauriEvents } from '../../platform/tauri/client.js';
import { can } from '../../shared/platform.js';
import { applyConnectorFailure, CONNECT_CONSENT_SYNC_FAILURE_MARKER, CONNECT_GRANT_COMMIT_FAILURE_MARKER, CONSENT_SYNC_FAILURE_MARKER, connectorErrorCopy, connectorFailure, connectorUiStep, localizeConnectorAlert, releaseBusy } from './connector-ui-state.js';
import { isImeComposing } from '../../shared/ime-guard.mjs';
import { pathBasename } from '../../shared/path-utils.js';
import { companionPackageMap } from '../../shared/companion-packages.js';

// 10 分钟:等待的是人完成浏览器 OAuth(2FA、慢邮箱登录、跨设备取码都可能
// 超过旧值 90s)。后端本地回调等待自身有 300s 上限,到时后端先显式失败;
// 这里的 10 分钟是 UI 兜底安全网,到时仍会显式取消后端登录,给用户一个
// 可重试的干净状态,而不是在用户快完成时取消。
const OAUTH_UI_TIMEOUT_MS = 600_000;

// 安装成功卡上报告的远端验证清单展示上限。tools/list 完全受远端控制：名字数
// 与单名长度都不能信任远端（React 转义防注入但不防布局灾难），展示前双重截断。
// 单名 64 与后端展示名上限（MAX_DISPLAY_NAME_CHARS，同文件下方）对齐。
const MAX_REPORTED_TOOLS = 8;
const MAX_REPORTED_TOOL_NAME_CHARS = 64;

const canStartExternalAuth = () => can('oauth') && can('externalAuth');

// 配置尝试的操作令牌（写进 attempt 元数据，供日志/追踪对齐一次配置流程）。
// 生成口径与 shared/chunked-file-upload.js、shared/authority-sync-diagnostics.js
// 的前缀令牌一致：前缀 + 时间戳(base36) + 随机尾。只在事件回调里调用，不在渲染期。
// eslint-disable-next-line sonarjs/pseudo-random -- not security-sensitive: attempt token, uniqueness only (same as reconnect backoff jitter)
const createBehaviorToken = (prefix) => prefix + '_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2);



// Log connector failures by code and step only: raw backend errors can carry
// URLs, device codes or account details that do not belong in the console.
const reportConnectorFailure = (connector, value, phase) => {
  const failure = connectorFailure(value, phase);
  console.error('connector failed:', {
    connector,
    code: failure.errorCode,
    step: connectorUiStep(null, phase),
  });
  return failure;
};

const isRestrictedExternalAuthTool = (tool) => !!tool && !!(
  tool.authRequired
  || tool.oauthMcp
  || tool.feishuCli
  || tool.wecomCli
  || tool.dingtalkCli
  || tool.tmeetCli
  || tool.imaOpenapi
);

const PlatformToolAction = ({ copy, t, ...props }) => {
  const isRestricted = isRestrictedExternalAuthTool(props.tool);
  // 无变更权限(Web 只读)或无法发起外部登录时,动作退化为纯状态徽标:
  // 受限工具显示「已连接」,其余显示「已安装」;未安装则不渲染任何动作。
  let statusLabel = null;
  if (!can('toolStoreMutations')) {
    statusLabel = isRestricted ? copy.connected : copy.installed;
  } else if (!canStartExternalAuth() && isRestricted) {
    statusLabel = copy.connected;
  }
  if (statusLabel && !props.tool?.installed) return null;
  if (statusLabel) {
    return (
      <span className={`${props.size === 'lg' ? 'px-6 py-2.5 text-[15px]' : 'px-4 py-1.5 text-[13px]'} rounded-full font-bold bg-emerald-50 dark:bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 whitespace-nowrap`}>
        {statusLabel}
      </span>
    );
  }
  // 已安装插件（上传/预置/自定义 MCP）的「导出」按钮只出现在详情页（size="lg"），
  // 列表卡片不展示（Web 只读已在上方 return 掉）；内置卡（builtin，非包）不导出；
  // 预置目录包不导出（exportable=false，与后端 export_installed_plugin 的拒绝口径
  // 一致：导出的 zip 受导入管线预置冲突保护、无法重新导入）。
  // 样式对齐 TsActionBtn 的次要按钮。
  const showExport = !!(props.size === 'lg' && props.tool && props.tool.installed && !props.tool.builtin && props.tool.exportable !== false && props.tool.backendId && props.onExport);
  const exportBtn = showExport && (
    <button
      type="button"
      data-testid="tool-store-export"
      data-tool-id={props.tool.backendId}
      disabled={!!props.busy}
      title={copy.recycleExport}
      onClick={(e) => { e.stopPropagation(); props.onExport(props.tool); }}
      className={`${props.size === 'lg' ? 'px-6 py-2.5 text-[15px]' : 'px-4 py-1.5 text-[13px]'} rounded-full font-bold transition-all active:scale-95 bg-slate-100 dark:bg-[#2C2C2E] border border-slate-200 dark:border-slate-700 text-slate-600 dark:text-slate-300 hover:bg-slate-200 dark:hover:bg-[#3A3A3C] whitespace-nowrap disabled:opacity-50 disabled:cursor-not-allowed`}
    >
      {copy.recycleExport}
    </button>
  );
  if (!exportBtn) return <TsActionBtn {...props} t={t} />;
  return (
    <div className="flex items-center gap-2">
      <TsActionBtn {...props} t={t} />
      {exportBtn}
    </div>
  );
};

const THIRD_PARTY_TOOL_LOGOS = {
  weather: 'assets/tool-icons/amap-user-v3.png',
  iwencai: 'assets/tool-icons/iwencai-user-v3.png',
  feishu: 'assets/tool-icons/wb-feishu.svg',
  wecom: 'assets/tool-icons/wecom-user.png',
  'wecom-bot': 'assets/tool-icons/wecom-user.png',
  dingtalk: 'assets/tool-icons/dingtalk-user-v2.png',
  tmeet: 'assets/tool-icons/wb-tencent-meeting.png',
  qcc: 'assets/tool-icons/qcc-user.png',
  'patsnap-search': 'assets/tool-icons/wb-patsnap-search.png',
  'tencent-docs': 'assets/tool-icons/wb-tencent-docs.png',
  ima: 'assets/tool-icons/wb-ima-mcp.png',
  obsidian: 'assets/tool-icons/obsidian.ico',
  'yuandian-mcp': 'assets/tool-icons/wb-yuandian-mcp.svg',
  3: 'assets/tool-icons/wb-qq-mail.jpg',
  5: 'assets/tool-icons/wb-lexiang.png',
  11: 'assets/tool-icons/wb-tapd.png',
  12: 'assets/tool-icons/wb-cnb-api.svg',
};

const FULL_TILE_LOGOS = new Set(['assets/tool-icons/amap-user-v3.png', 'assets/tool-icons/dingtalk-user-v2.png', 'assets/tool-icons/iwencai-user-v3.png', 'assets/tool-icons/qcc-user.png', 'assets/tool-icons/wb-ima-mcp.png', 'assets/tool-icons/wb-tencent-meeting.png', 'assets/tool-icons/wb-yuandian-mcp.svg', 'assets/tool-icons/wecom-user.png']);
const CROPPED_TILE_LOGOS = new Set(['assets/tool-icons/wb-yuandian-mcp.svg']);

const TsToolIcon = ({ tool, className = '', imageClassName = 'h-8 w-8', fallbackSize = 30, fallbackStrokeWidth = 1.5, children }) => {
  const Icon = tool.icon;
  const isFullTileLogo = tool.logoSrc && FULL_TILE_LOGOS.has(tool.logoSrc);
  const cropTileLogo = tool.logoSrc && CROPPED_TILE_LOGOS.has(tool.logoSrc);
  const logoBg = isFullTileLogo ? 'bg-transparent' : 'bg-white dark:bg-white';
  const logoShell = tool.logoSrc ? `${logoBg} text-slate-900` : `${tool.color} text-white`;
  return (
    <div className={`relative flex items-center justify-center overflow-hidden ${logoShell} ${className}`}>
      {tool.logoSrc ? (
        <img
          src={tool.logoSrc}
          alt=""
          className={isFullTileLogo ? `h-full w-full rounded-[inherit] object-cover ${cropTileLogo ? 'scale-[1.22]' : ''}` : `object-contain ${imageClassName}`}
          loading="lazy"
        />
      ) : (
        <Icon size={fallbackSize} strokeWidth={fallbackStrokeWidth} />
      )}
      {children}
    </div>
  );
};

const oauthUiTimeoutResult = (serverName) => ({
  status: 'timeout',
  message: '',
  server_name: serverName,
});

const oauthServerNameForTool = (tool) => tool?.oauthServerName || tool?.serverName || null;

const withUiTimeout = (promise, timeoutMs, fallbackResult) => {
  let timeoutId = null;
  const timeoutPromise = new Promise(resolve => {
    timeoutId = setTimeout(() => resolve(fallbackResult), timeoutMs);
  });
  return Promise.race([promise, timeoutPromise]).finally(() => {
    if (timeoutId) clearTimeout(timeoutId);
  });
};

    const FeishuStepIcon = ({ st }) => {
      if (st === 'done') return <span className="w-5 h-5 rounded-full bg-emerald-500 grid place-items-center text-white text-[11px]">✓</span>;
      if (st === 'active') return <span className="w-5 h-5 rounded-full bg-blue-600 grid place-items-center text-white text-[10px] animate-pulse">●</span>;
      if (st === 'error') return <span className="w-5 h-5 rounded-full bg-rose-500 grid place-items-center text-white text-[11px]">✕</span>;
      return <span className="w-5 h-5 rounded-full border-2 border-slate-300 dark:border-white/20 inline-block" />;
    };
    const FeishuBar = ({ pct, creep }) => (
      <div className="mt-1.5 h-1.5 w-full rounded-full bg-slate-200 dark:bg-white/10 overflow-hidden">
        <div className={`h-full rounded-full transition-all ${creep ? 'bg-blue-500' : 'bg-emerald-500'}`} style={{ width: (pct || 0) + '%' }} />
      </div>
    );
    // Stable empty array/object defaults: inline [] and {} are new references on every render, which makes memoized children re-render repeatedly.
    const EMPTY_STEPS = [];
    const EMPTY_COPY = {};
    const EMPTY_ERRORS = {};
    const NOOP = () => {};
    const FeishuFlowCard = ({ flow, onRetry, onCancel, name = '', twoStep = true, browserAuth = false, steps = EMPTY_STEPS, copy = EMPTY_COPY, errors = EMPTY_ERRORS, onBrowserOpenError = NOOP }) => {
      if (!flow) return null;
      const isErr = flow.phase === 'error';
      return (
        <div className="mb-8 rounded-2xl border border-slate-200 dark:border-white/10 bg-slate-50 dark:bg-white/5 overflow-hidden">
          <div className="flex items-center gap-3 px-5 pt-4 pb-2">
            <span className={`w-2 h-2 rounded-full ${isErr ? 'bg-rose-500' : 'bg-blue-500 animate-pulse'}`} />
            <span className="font-semibold text-[14px] text-slate-900 dark:text-slate-100">{isErr ? copy.incomplete(name) : (flow.phase === 'done' ? copy.connected(name) : copy.connecting(name))}</span>
            <span className="flex-1" />
            {(flow.phase === 'running' || flow.phase === 'qr') && <button type="button" onClick={onCancel} className="text-[12px] text-slate-400 hover:text-slate-600 dark:hover:text-slate-200">{copy.cancel}</button>}
          </div>
          <div className="px-5 pb-4 space-y-1">
            {steps.map(s => {
              const st = (flow.steps && flow.steps[s.key]) || 'wait';
              const active = st === 'active';
              return (
                <div key={s.key} className={`flex gap-3 py-1.5 ${st === 'wait' ? 'opacity-45' : ''}`}>
                  <div className="pt-0.5"><FeishuStepIcon st={st} /></div>
                  <div className="flex-1 min-w-0">
                    <div className={`text-[13.5px] font-medium ${st === 'done' ? 'text-slate-400 line-through decoration-slate-300' : 'text-slate-900 dark:text-slate-100'}`}>{s.label}</div>
                    {active && s.key === 'runtime' && (<><FeishuBar pct={flow.pct} /><div className="text-[11px] text-slate-400 mt-1">{copy.extracting(Math.round(flow.pct || 0))}</div></>)}
                    {active && s.key === 'cli' && (<><FeishuBar pct={flow.pct} creep /><div className="flex items-center justify-between mt-1"><div className="text-[11px] text-slate-400 truncate max-w-[260px] font-mono">{flow.log || copy.installStarting}</div><div className="text-[11px] text-slate-400 tabular-nums">{copy.elapsed(flow.sec || 0)}</div></div></>)}
                    {!active && <div className="text-[11.5px] text-slate-400">{s.sub}</div>}
                  </div>
                </div>
              );
            })}
          </div>
          {flow.phase === 'qr' && browserAuth && (
            <div className="px-5 pb-5">
              <div className="flex items-center gap-3 rounded-xl bg-white dark:bg-black/30 border border-slate-200 dark:border-white/10 px-4 py-3">
                <span className="w-2.5 h-2.5 rounded-full bg-blue-500 animate-pulse shrink-0" />
                <div className="min-w-0 flex-1">
                  <div className="font-medium text-[14px] text-slate-900 dark:text-slate-100">{copy.browserOpened}</div>
                  <div className="text-[12px] text-slate-500 dark:text-slate-400 mt-0.5">{copy.browserHint}</div>
                </div>
                {flow.qrUrl && (
                  <button type="button"
                    onClick={() => invokeTauri('open_external_url', { url: flow.qrUrl }).catch(onBrowserOpenError)}
                    className="shrink-0 text-[13px] text-blue-600 dark:text-blue-400 hover:underline"
                  >
                    {copy.reopen}
                  </button>
                )}
              </div>
            </div>
          )}
          {flow.phase === 'qr' && !browserAuth && flow.qr && (
            <div className="px-5 pb-5">
              <div className="flex items-center gap-5 p-4 rounded-xl bg-white dark:bg-black/30 border border-slate-200 dark:border-white/10">
                <img src={flow.qr} alt={copy.qrAlt(name)} loading="lazy" decoding="async" className="w-36 h-36 rounded-xl border border-slate-200 bg-white shrink-0" />
                <div>
                  <div className="font-medium text-[14px] mb-1 text-slate-900 dark:text-slate-100">{twoStep ? (flow.qrPhase === 'authorize' ? copy.authorizeStep : copy.registerStep) : copy.scanLogin(name)}</div>
                  <div className="text-[12px] text-slate-500 dark:text-slate-400 mb-3">{copy.scanHint(name)}</div>
                  {flow.userCode && (
                    <div className="mb-3 inline-flex flex-col gap-1 rounded-lg bg-slate-100 dark:bg-white/10 px-3 py-2">
                      <span className="text-[11px] text-slate-500 dark:text-slate-400">{copy.userCode}</span>
                      <span className="font-mono text-[18px] font-bold tracking-wider text-slate-900 dark:text-white">{flow.userCode}</span>
                    </div>
                  )}
                  {flow.qrUrl && <button type="button" onClick={() => invokeTauri('open_external_url', { url: flow.qrUrl }).catch(onBrowserOpenError)} className="text-[13px] text-blue-600 dark:text-blue-400 hover:underline">{copy.openBrowser}</button>}
                </div>
              </div>
            </div>
          )}
          {isErr && (
            <div className="px-5 pb-5">
              <div className="rounded-xl border border-rose-200 dark:border-rose-500/30 bg-rose-50 dark:bg-rose-500/10 p-3">
                <div className="text-[13px] font-medium text-rose-700 dark:text-rose-300 mb-1.5">{copy.connectionIncomplete}</div>
                <div className="text-[12px] leading-relaxed text-rose-800/80 dark:text-rose-200/70">
                  {connectorErrorCopy(errors, flow.errorCode) || errors.unknown || copy.connectionIncomplete}
                </div>
                <div className="flex gap-2 mt-3 justify-end">
                  <button type="button" onClick={onCancel} className="px-3 py-1.5 rounded-lg bg-slate-200 dark:bg-white/10 text-slate-700 dark:text-slate-100 text-[13px]">{copy.close}</button>
                  <button type="button" onClick={onRetry} className="px-3 py-1.5 rounded-lg bg-blue-600 text-white text-[13px]">{copy.retry}</button>
                </div>
              </div>
            </div>
          )}
        </div>
      );
    };
    // 商店列表行内的迷你进度（详情弹窗关掉后，后台仍在跑）
    const FeishuMini = ({ flow, onClick, copy }) => {
      const label = flow.phase === 'qr' ? copy.scan
        : (flow.active === 'cli' ? copy.install(Math.round(flow.pct || 0))
        : (flow.active === 'runtime' ? copy.extract(Math.round(flow.pct || 0)) : copy.connecting));
      return (
        <button type="button" onClick={(e) => { e.stopPropagation(); onClick(); }} title={copy.title} className="shrink-0 flex items-center gap-1.5 pl-1.5 pr-2.5 py-1.5 rounded-full bg-blue-50 dark:bg-blue-500/10 border border-blue-200 dark:border-blue-500/30 text-blue-600 dark:text-blue-300 text-[12px] font-medium">
          <Spinner size={12} tone="brand" />
          <span className="tabular-nums whitespace-nowrap">{label}</span>
        </button>
      );
    };

    // ── Connector connection flows (factory consolidating the four verbatim feishu/wecom/dingtalk/tmeet mirrors) ──
    // ToolStoreView unmounts on left-column switches; connecting is a long flow (CLI install ~40s + QR scan) and progress/listeners/
    // stopwatch in component useState would all be lost on leaving the tool store → the button flips back to "Connect". So the store
    // hangs off a module-level singleton living outside the component lifecycle; components only subscribe to mirror it into rendering.
    // The four connectors' previous store singleton/listener installer/connect·disconnect·resetFlow·retry quartets were verbatim
    // identical; every behavioral difference is collapsed into a createConnectorFlow config option (each maps to the original
    // implementation — do not casually "unify" them):
    //   twoStep        Feishu two-stage QR scan: after ensure_cli advance the connect step, then begin; the rest single-stage.
    //   qrStepsExtra   Feishu's QR event additionally marks the connect step done (two-stage stage one already finished).
    //   qrPayloadExtra Extra fields on the QR event: dingtalk user_code; tmeet browserAuth flag.
    //   openAuthUrl    When tmeet's QR event carries a url, open the browser directly (embedded-QR render fallback).
    //   connectedMode  apply=fire-and-forget skill write (feishu/wecom); applyAwait=await the skill write,
    //                  turning failure into a flow error (dingtalk); readinessAwait=re-verify the real login
    //                  state via bundle_readiness before writing skills (tmeet).
    //   beginStage     Failure-reporting stage once connect begin is dispatched: feishu=register (two-stage), others=authorize.
    /* eslint-disable unicorn/no-this-outside-of-class -- module-level connection store singleton; object-literal methods reference itself via this, and converting to a class would just move the same complexity */
    const createFlowStore = () => ({
      flow: null,
      tick: null,
      // Latched while the LAST settled connect of this connector failed its consent persist or its
      // post-auth skill write — the backend revokes the fresh grant (or never lands it) on either,
      // so the connected banner must keep its title-only fallback (round-6 review P2).
      // Lives on the module-level store, not the component: the failure can settle while the
      // store view is unmounted, and the latch must survive remount AND card dismissal until
      // a connect reaches done (review #741 P2 — a component-local latch restarted at false
      // on remount, so the connected banner claimed enabled-by-default over a fail-closed backend).
      consentSyncFailed: false,
      listenersReady: false,
      subs: new Set(),
      subscribe(fn) { this.subs.add(fn); return () => { this.subs.delete(fn); }; },
      setFlow(u) { this.flow = (typeof u === 'function') ? u(this.flow) : u; this.subs.forEach(fn => { try { fn(this.flow); } catch { /* no-op by design; see surrounding context */ } }); },
      // Same broadcast discipline as setFlow: subscribers re-mirror both fields, so a latch-only
      // change (the failure can land after the card was closed, where the flow write null-guards
      // to a no-op) still wakes mounted components.
      setConsentSyncFailed(v) { this.consentSyncFailed = !!v; this.subs.forEach(fn => { try { fn(this.flow); } catch { /* no-op by design; see surrounding context */ } }); },
      startTick() {
        this.stopTick();
        this.tick = setInterval(() => this.setFlow(f => {
          if (!f || f.phase !== 'running') return f;
          const nf = { ...f, sec: (f.sec || 0) + 1 };
          if (f.active === 'cli') nf.pct = Math.min(90, (f.pct || 0) + (90 - (f.pct || 0)) * 0.06 + 1);
          return nf;
        }), 1000);
      },
      stopTick() { if (this.tick) { clearInterval(this.tick); this.tick = null; } },
    });
    /* eslint-enable unicorn/no-this-outside-of-class -- module-level connection store singleton */
    const feishuConn = createFlowStore();
    const wecomConn = createFlowStore();
    const dingtalkConn = createFlowStore();
    const tmeetConn = createFlowStore();

    const createConnectorFlow = (cfg) => {
      const conn = cfg.conn;
      // Backend connection events register only once (idempotent; no duplicate registration across repeated ToolStoreView mounts).
      // Failures are stored as error codes and localized at render time, so a language switch after the first install still applies.
      const ensureListeners = () => {
        if (conn.listenersReady) return;
        const ev = isTauriAvailable() ? tauriEvents : null;
        if (!ev) return;
        conn.listenersReady = true;
        ev.listen(cfg.events.qr, (e) => {
          const p = e.payload || {};
          conn.stopTick();
          if (cfg.openAuthUrl && p.url) {
            // Log without the error: the rejection carries the full auth URL (device-code-bearing),
            // which must not land in the console; reopening stays available via the card's button.
            invokeTauri('open_external_url', { url: p.url }).catch(() => {
              console.error('open tmeet auth url failed');
            });
          }
          // Flow null = the card was closed (cancel/close) before the event landed;
          // a late QR would fabricate a fresh card (and re-open wecom's modal) that
          // the backend generation guards cannot cover across a reconnect.
          conn.setFlow(f => {
            if (!f) return f;
            const prev = f.steps || {};
            return {
              ...f, phase: 'qr', active: 'qr',
              steps: { ...prev, runtime: prev.runtime || 'done', cli: prev.cli === 'active' ? 'done' : (prev.cli || 'done'), ...(cfg.qrStepsExtra), qr: 'active' },
              qr: p.qr_data_url, qrUrl: p.url, qrPhase: p.phase, ...(cfg.qrPayloadExtra && cfg.qrPayloadExtra(p)),
            };
          });
        });
        ev.listen(cfg.events.connected, cfg.connectedMode === 'apply' ? () => {
          conn.stopTick();
          // A fresh connect reached done → an earlier consent-persist latch is stale. Store-level now
          // (review #741 P2): on this fire-and-forget channel done precedes the consent settle, so if
          // THIS connect's own persist fails, the classification below re-latches.
          conn.setConsentSyncFailed(false);
          // Flow null = the card was closed (cancel) before the event landed;
          // writing would resurrect a zombie "done" card.
          conn.setFlow(f => (f ? { ...f, phase: 'done', steps: { ...f.steps, qr: 'done' } } : f));
          // Connected → write skills per the rules (connect grants enable) + broadcast refresh; view-independent, so it lives in the global listener.
          // Round-33 MAJOR 2 + round-35 MAJOR 1 (review #455): the fire-and-forget write is consent-critical — a lost
          // grant leaves the connector off until the user reconnects, silently. The
          // failure is surfaced ON THE CARD via applyConnectorFailure (the console-only reportConnectorFailure call was
          // the round-35 review's finding — success toast + connected card while only the console saw the error): the
          // backend message carries the connect consent marker (CONNECT_CONSENT_SYNC_FAILURE_MARKER, pinned on both
          // sides — ima-pattern substring match) → the dedicated connect_consent_persist_failed copy; anything else
          // keeps the step's localized copy. (feat/connector-connect-grants-enable: the connect channel records an
          // ENABLE grant and is fail-closed on persist failure, hence its own marker/code — the install channels keep
          // the original CONSENT_SYNC_FAILURE_MARKER and consent_persist_failed.)
          // Round-37 F2 (review #455): the collapse timer is armed only AFTER the write settles — arming it
          // synchronously let a failure resolving after 1.8s land on a nulled flow (the null guard no-op'ing),
          // re-creating the silent-failure state. A slow write keeps the done card up until it resolves; a failed
          // write swaps in the error card and stays (no auto-collapse on errors, same as the awaited branch).
          // Round-38 (review #741): the composer tools-changed broadcast must ride the write's SETTLEMENT, not
          // the done phase — done is written synchronously above while the consent grant settles later, so a
          // done-phase broadcast lets a mounted composer refetch the pre-grant state and render the connector
          // OFF until the next broadcast (and the round-3 review removed the shared done-phase broadcast for
          // exactly that waste). Notify after the write settles instead, on BOTH paths: a failed write leaves
          // abort/revoke state a refresh should still pick up (notifying when nothing changed is harmless).
          // The awaited branch (dingtalk/tmeet) notifies in its own listener paths below — success included
          // (round-3 review: the success notify previously lived only in the done phase of the mounted
          // subscription, so an unmounted store view's composer never learned of a successful connect).
          invokeTauri(cfg.commands.applySkills).then(
            () => {
              // Post-settle composer refresh (Round-38 above): the grant is now readable.
              notifyComposerToolsChanged();
              // Auto-collapse the flow card later (the detail dialog's "Connected" state is now driven by derived
              // connection state). The collapse must only close a card that already reached 'done': a stale timer
              // from the previous round must not destroy a card the user re-opened within the window (and strand the
              // busy slot with it).
              setTimeout(() => conn.setFlow(f => (f && f.phase === 'done' ? null : f)), 1800);
            },
            (e) => {
              const msg = String(e && e.message ? e.message : e);
              const failure = msg.includes(CONNECT_CONSENT_SYNC_FAILURE_MARKER)
                ? { code: 'connect_consent_persist_failed' }
                : msg.includes(CONNECT_GRANT_COMMIT_FAILURE_MARKER)
                  ? { code: 'connect_consent_commit_incomplete' }
                  : { code: 'skills_enable_failed' };
              // Latch on the store BEFORE the flow write: the card may already be closed (the write
              // below null-guards to a no-op) and the latch must survive that — plus any remount and
              // dismissal — so the connected banner keeps the title-only copy (review #741 P2).
              // EVERY rejection of this write is post-auth (round-6 review P2): a persist failure
              // stays fail-closed, and an ordinary materialization failure REVOKES the fresh grant —
              // either way the backend is not enabled-by-default, and the marker-only latch left the
              // enabled-by-default banner showing over a disabled connector once the error card was
              // dismissed.
              // Round-9 review P2: the commit-incomplete class does NOT
              // latch — its standing grant keeps the connector enabled, so
              // the enabled banner stays truthful for it (unlike both
              // fail-closed classes).
              if (failure.code !== 'connect_consent_commit_incomplete') conn.setConsentSyncFailed(true);
              reportConnectorFailure(cfg.key, failure, 'cli');
              // Same null guard as the awaited branch: a failure landing after the card was closed must not fabricate one.
              conn.setFlow(f => (f ? applyConnectorFailure(f, failure, 'cli') : f));
              // Round-38: notify on failure too — the write's abort/revoke paths still leave backend
              // state a composer refresh should pick up (harmless when nothing changed).
              notifyComposerToolsChanged();
            },
          );
        } : async () => {
          conn.stopTick();
          try {
            if (cfg.readiness) {
              // Double-check the real login state (unified readiness; the old tmeet_status call is retired)
              const status = await invokeTauri('bundle_readiness', { bundleId: cfg.readiness.bundleId });
              if (!(status && status.ready)) {
                const authError = new Error('auth_failed');
                authError.code = 'auth_failed';
                throw authError;
              }
            }
            await invokeTauri(cfg.commands.applySkills);
            // A fresh connect reached done → an earlier consent-persist latch is stale. Store-level
            // now (review #741 P2); on the awaited channel done only trails a successful apply, so
            // nothing re-latches afterwards.
            conn.setConsentSyncFailed(false);
            // Round-38 + round-3 review: the success notify lives here (post-apply,
            // view-independent) instead of the mounted subscription's done phase —
            // an unmounted store view's composer must learn of the connector
            // flipping enabled too (parity with the catch below).
            notifyComposerToolsChanged();
            // Same null guard as above: the awaited apply gives cancel a wide window.
            conn.setFlow(f => (f ? { ...f, phase: 'done', steps: { ...f.steps, qr: 'done' } } : f));
            // Same done-only collapse guard as the apply-mode listener above: a
            // stale timer must not close a freshly re-opened card.
            setTimeout(() => conn.setFlow(f => (f && f.phase === 'done' ? null : f)), 1800);
          } catch (e) {
            // readinessAwait (tmeet) passes the readiness re-check's auth_failed through; a consent-persist failure
            // (the backend copy carries the connect marker) reports connect_consent_persist_failed — "Try again"
            // cannot fix a persist failure; every other failure after authorization completed (dingtalk's awaited
            // apply, tmeet's own skill write) reports skills_enable_failed — the sign-in demonstrably succeeded on
            // those paths.
            // Round-35 MAJOR 1 (review #455): without this classification the consent_persist_failed catalog entry
            // was unreachable for every connector.
            const authIncomplete = cfg.connectedMode !== 'applyAwait' && e && e.code === 'auth_failed';
            const msg = String(e && e.message ? e.message : e);
            const failure = authIncomplete
              ? e
              : msg.includes(CONNECT_CONSENT_SYNC_FAILURE_MARKER)
                ? { code: 'connect_consent_persist_failed' }
                : msg.includes(CONNECT_GRANT_COMMIT_FAILURE_MARKER)
                  ? { code: 'connect_consent_commit_incomplete' }
                  : { code: 'skills_enable_failed' };
            // Latch on the store BEFORE the flow write — same closed-card/remount reasoning as the
            // fire-and-forget branch above (review #741 P2). Both post-auth classes latch (round-6
            // review P2): an ordinary materialization failure revokes the fresh grant exactly like
            // a persist failure, so the banner keeps the title-only copy for either. Only the
            // pre-apply auth failures (authIncomplete, tmeet's readiness re-check) stay unlatched —
            // no grant was attempted, the backend state is untouched.
            if (failure.code !== 'auth_failed' && failure.code !== 'connect_consent_commit_incomplete')
              conn.setConsentSyncFailed(true);
            reportConnectorFailure(cfg.key, failure, 'qr');
            // Same null guard: a failure landing after the card was closed must not fabricate one.
            conn.setFlow(f => (f ? applyConnectorFailure(f, failure, 'qr') : f));
            // Round-38 parity with the fire-and-forget branch (round-2 review m7): the awaited
            // apply's failure path also churns backend state (deny-first grant + revoke), so the
            // composer must refetch here too instead of waiting for the next unrelated broadcast.
            notifyComposerToolsChanged();
          }
        });
        ev.listen(cfg.events.error, (e) => {
          const p = e.payload || {};
          reportConnectorFailure(cfg.key, p, p.phase);
          conn.stopTick();
          // Flow null = the card was closed (cancel/close) before the event landed;
          // applyConnectorFailure would resurrect a fresh error card from nothing.
          conn.setFlow(f => (f ? applyConnectorFailure(f, p, p.phase) : f));
        });
      };
      // Component-side quartet handlers: deps are injected from the component closure at call time (same semantics
      // as the original in-component quartet); busyId is cleared in event callbacks/error branches. The configuration
      // telemetry hooks (begin/finishToolConfiguration + findLocalizedTool) ride along as optional deps.
      const connect = async ({ setBusyId, busyRef, detailCopy, beginToolConfiguration: beginCfg, finishToolConfiguration: finishCfg, findLocalizedTool: findTool }) => {
        // 共享忙碌槽位:另一操作在跑时启动会经 setBusyId(cfg.key) 抢走其槽位、
        // 令对方按钮中途放闸,故拒绝重叠启动(retry 复用本路径,同获保护)。
        if (busyRef.current) return;
        if (beginCfg) beginCfg(findTool(cfg.key), 'marketplace');
        setBusyId(cfg.key);
        ensureListeners();
        // Open the flow card (non-blocking dialog): start the "Prepare runtime" step. Written to the cross-view store, it survives switching away.
        conn.setFlow({ phase: 'running', steps: { runtime: 'active' }, active: 'runtime', pct: 0, sec: 0, log: '' });
        // Client-side stopwatch + crawling bar: the backend progress event overrides with a real pct when present; without one this still avoids looking frozen.
        conn.startTick();
        let stage = 'cli';
        try {
          // ① Ensure CLI (installed online on first use)
          conn.setFlow(f => ({ ...f, active: 'cli', pct: 0, log: detailCopy.flow.installStarting, steps: { ...(f && f.steps), runtime: 'done', cli: 'active' } }));
          await invokeTauri(cfg.commands.ensureCli);
          // A cancel/close during the (potentially long) CLI install closed the
          // card; resetFlow already stopped the tick and released the busy slot.
          // Starting a backend round now would run invisibly and emit onto
          // nothing — stop instead of connecting for a dismissed card.
          if (!conn.flow) return;
          conn.setFlow(cfg.twoStep
            // ② Connection orchestration (two-stage: advance the connect step; the backend emits qr / connected / error)
            ? f => ({ ...f, active: 'connect', pct: 100, steps: { ...(f && f.steps), cli: 'done', connect: 'active' } })
            : f => ({ ...f, pct: 100, steps: { ...(f && f.steps), cli: 'done' } }));
          stage = cfg.beginStage;
          await invokeTauri(cfg.commands.begin);
        } catch (e) {
          if (finishCfg) finishCfg(cfg.key, false);
          reportConnectorFailure(cfg.key, e, stage);
          conn.stopTick();
          // 失败收尾只释放自己的槽位:异步期间 busyId 可能已易主(同 releaseBusy 纪律)。
          setBusyId(busy => releaseBusy(busy, cfg.key));
          // Same null guard as the listeners: a rejection landing after the card
          // was closed (cancel during ensureCli/begin) must not fabricate one.
          // (round-4 m-5: the unguarded duplicate above this guard fabricated an
          // error card from null and made the guard dead code — removed.)
          conn.setFlow(f => (f ? applyConnectorFailure(f, e, stage) : f));
        }
      };
      // Cancel/close the flow card: mark cancelled + kill child processes + clear state.
      // Deliberately does NOT clear conn.consentSyncFailed: the fail-closed backend outlives the
      // dismissed error card, and the connected banner must keep its title-only fallback until a
      // connect reaches done (review #741 P2 — clearing here re-armed the enabled-by-default claim).
      const resetFlow = ({ setBusyId, finishToolConfiguration: finishCfg }) => {
        if (finishCfg) finishCfg(cfg.key, false);
        conn.stopTick();
        invokeTauri(cfg.commands.cancel).catch(() => {});
        conn.setFlow(null);
        // 收起弹窗只释放自己的槽位:此时用户可能已发起另一个工具操作。
        setBusyId(busy => releaseBusy(busy, cfg.key));
      };
      const disconnect = async ({ setBusyId, busyRef, storeCopy, detailCopy, loadBackendState, setAlert }) => {
        if (busyRef.current) return;
        setBusyId(cfg.key);
        try {
          await invokeTauri(cfg.commands.logout);
          // Disconnect → withdraw skills (should_show flips to false) + broadcast refresh; connection state is re-fetched via readiness.
          await invokeTauri(cfg.commands.applySkills).catch(() => {});
          await loadBackendState();
          setAlert({ visible: true, loading: false, title: cfg.disconnectedTitle({ storeCopy, detailCopy }), isInstall: false, isError: false });
          notifyComposerToolsChanged();
        } catch (e) {
          console.error(`${cfg.key} logout failed:`, e);
          setAlert({ visible: true, loading: false, title: detailCopy.actions.operationFailed, isError: true });
        } finally {
          // 断开收尾只释放自己的槽位:logout 期间别的操作可能已接手 busyId。
          setBusyId(busy => releaseBusy(busy, cfg.key));
        }
      };
      return { conn, ensureListeners, connect, disconnect, resetFlow };
    };

    const feishuFlowApi = createConnectorFlow({
      key: 'feishu', conn: feishuConn, twoStep: true, beginStage: 'register',
      events: { qr: 'feishu:qr', connected: 'feishu:connected', error: 'feishu:error' },
      commands: { ensureCli: 'feishu_ensure_cli', begin: 'feishu_connect_begin', cancel: 'feishu_cancel', logout: 'feishu_logout', applySkills: 'feishu_apply_skills' },
      qrStepsExtra: { connect: 'done' },
      connectedMode: 'apply',
      disconnectedTitle: ({ storeCopy }) => storeCopy.disconnectedTool(storeCopy.toolNames.feishu),
    });
    const ensureFeishuListeners = feishuFlowApi.ensureListeners;

    const wecomFlowApi = createConnectorFlow({
      key: 'wecom', conn: wecomConn, twoStep: false, beginStage: 'authorize',
      events: { qr: 'wecom:qr', connected: 'wecom:connected', error: 'wecom:error' },
      commands: { ensureCli: 'wecom_ensure_cli', begin: 'wecom_connect_begin', cancel: 'wecom_cancel', logout: 'wecom_logout', applySkills: 'wecom_apply_skills' },
      connectedMode: 'apply',
      disconnectedTitle: ({ storeCopy }) => storeCopy.disconnectedTool(storeCopy.toolNames.wecom),
    });
    const ensureWecomListeners = wecomFlowApi.ensureListeners;

    const dingtalkFlowApi = createConnectorFlow({
      key: 'dingtalk', conn: dingtalkConn, twoStep: false, beginStage: 'authorize',
      events: { qr: 'dingtalk:qr', connected: 'dingtalk:connected', error: 'dingtalk:error' },
      commands: { ensureCli: 'dingtalk_ensure_cli', begin: 'dingtalk_connect_begin', cancel: 'dingtalk_cancel', logout: 'dingtalk_logout', applySkills: 'dingtalk_apply_skills' },
      qrPayloadExtra: p => ({ userCode: p.user_code }),
      connectedMode: 'applyAwait',
      disconnectedTitle: ({ storeCopy }) => storeCopy.disconnectedTool(storeCopy.toolNames.dingtalk),
    });
    const ensureDingtalkListeners = dingtalkFlowApi.ensureListeners;

    const tmeetFlowApi = createConnectorFlow({
      key: 'tmeet', conn: tmeetConn, twoStep: false, beginStage: 'authorize',
      events: { qr: 'tmeet:qr', connected: 'tmeet:connected', error: 'tmeet:error' },
      commands: { ensureCli: 'tmeet_ensure_cli', begin: 'tmeet_connect_begin', cancel: 'tmeet_cancel', logout: 'tmeet_logout', applySkills: 'tmeet_apply_skills' },
      qrPayloadExtra: () => ({ browserAuth: true }),
      openAuthUrl: true,
      connectedMode: 'readinessAwait',
      readiness: { bundleId: 'tmeet' },
      disconnectedTitle: ({ detailCopy }) => detailCopy.actions.disconnectedTmeet,
    });
    const ensureTmeetListeners = tmeetFlowApi.ensureListeners;
    // Routing table for the CLI connector cards (consumed by ToolStoreView.handleAction; order mirrors the original if-chain order).
    const CONNECTOR_FLOW_APIS = { feishu: feishuFlowApi, wecom: wecomFlowApi, dingtalk: dingtalkFlowApi, tmeet: tmeetFlowApi };
    const CLI_FLOW_TOOLS = { feishu: { cliKey: 'feishuCli' }, wecom: { cliKey: 'wecomCli' }, dingtalk: { cliKey: 'dingtalkCli' }, tmeet: { cliKey: 'tmeetCli' } };

    // Component-level mirror effect subscribing to the cross-view store (shared by the four connectors):
    // mirrors store state into local rendering and finalizes on done/failure (alert dialog, connection-state
    // refresh). The real listeners/stopwatch live in the module-level conn singleton, surviving view switches.
    // tmeet's done toast uses a detailCopy phrase via doneTitle; others pass evaluated storeCopy.connectedTool(...).
    // doneSettlesLater (the fire-and-forget 'apply' connectors): their done phase is written synchronously
    // while the consent grant settles later, so the done toast stays title-only — the "enabled by default"
    // subtitle would be a claim the write has not made yet (round-1 review), and the alert's installHint
    // fallback must be suppressed along with it (round-3 review: the fallback copy still says "off by
    // default", the exact claim this flow removes — a falsy subtitle alone renders it). The awaited
    // branches' done already trails their apply, so their subtitle is accurate at done time.
    // Returns consentSyncFailed: latched while the LAST settled connect of this connector failed its
    // consent persist — the connected banner must not claim enabled-by-default over a fail-closed state,
    // so it falls back to the title-only copy until the next connect reaches done (round-3 review).
    // The latch itself lives on the module-level conn store (review #741 P2): the failure can settle
    // while this view is unmounted, so owning it in component useState lost it on remount.
    // useSyncExternalStore mirrors the store field into rendering — React re-reads the store on every
    // mount, so a latch that landed while unmounted is picked up by hydration itself instead of a
    // fresh useState(false) re-arming the enabled-by-default banner.
    const useConnectorFlowSubscription = ({ enabled, conn, ensureListeners, setFlow, detailCopy, setBusyId, loadBackendState, setAlert, doneTitle, toolId, finishToolConfiguration: finishCfg, doneSettlesLater }) => {
      // The subscription effect runs once per enabled state; the toast copy goes
      // through a latest-ref so a "connected" toast raised after a mid-flow
      // language switch uses the current language, like the failure card does.
      const toastCopyRef = useRef(null);
      const consentSyncFailed = useSyncExternalStore(
        (onStoreChange) => conn.subscribe(onStoreChange),
        () => conn.consentSyncFailed,
      );
      useEffect(() => {
        toastCopyRef.current = { doneTitle, enabledSubtitle: detailCopy.actions.enabled };
      });
      useEffect(() => {
        if (!enabled) return;
        ensureListeners();
        let prevPhase = conn.flow && conn.flow.phase;
        const unsub = conn.subscribe((flow) => {
          setFlow(flow);
          const ph = flow && flow.phase;
          if (ph !== prevPhase) {
            if (ph === 'done') {
              if (finishCfg) finishCfg(toolId, true);
              // 只释放自己的槽位(见 releaseBusy):完成事件可能晚到,彼时 busyId 已易主。
              setBusyId(busy => releaseBusy(busy, toolId));
              loadBackendState();
              setAlert({ visible: true, loading: false, title: toastCopyRef.current && toastCopyRef.current.doneTitle, subtitle: doneSettlesLater ? undefined : toastCopyRef.current && toastCopyRef.current.enabledSubtitle, suppressHint: !!doneSettlesLater, isInstall: true, isError: false, toolId });
              // The latch's stale-on-done clear moved to the store's done WRITES (both listener
              // branches) — a transition observed here may be the hydration of a done that landed
              // while unmounted, and a mount-time clear would resurrect the P2 bug in reverse.
              // No composer broadcast here: for the fire-and-forget connectors
              // done is written synchronously, so this broadcast landed BEFORE
              // their consent grant settled — a provably wasted pre-grant
              // refresh (round-3 review). Their authoritative composer refresh
              // is the post-settle notify in the apply-mode listener (Round-38);
              // the awaited branches notify in their own listener paths too, so
              // every notify is settle-ordered and view-independent.
            } else if (ph === 'error') {
              if (finishCfg) finishCfg(toolId, false);
              setBusyId(busy => releaseBusy(busy, toolId));
              // The consent-persist latch is set at the store by the listener that CLASSIFIES the
              // failure — the view may be unmounted here, and the error card may even never have
              // been written (null-guarded). Latching in this mounted callback was the P2 bug.
            }
            prevPhase = ph;
          }
        });
        setFlow(conn.flow); // hydrate the current progress on (re)mount
        return unsub;
      // eslint-disable-next-line react-hooks/exhaustive-deps -- subscription mounts/unmounts only with externalAuthAvailable; failures are stored as error codes and localized at render time, so resubscribing on copy changes is unnecessary
      }, [enabled]);
      return consentSyncFailed;
    };

    // z-[200] modal backdrop: translucent black + background blur; clicking closes the dialog when onClose is
    // passed (otherwise inert, e.g. config dialog/Obsidian guide). Content-layer semantics (stopPropagation,
    // Escape guard) stay inside each dialog; the backdrop only paints and optionally closes on click.
    const ModalBackdrop = ({ onClose, onKeyDown, children }) => (
      // biome-ignore lint/a11y/noStaticElementInteractions: backdrop click-to-close layer, non-interactive container
      <div
        className="fixed inset-0 z-[200] flex items-center justify-center bg-black/40 p-4 backdrop-blur-sm"
        onClick={onClose}
        onKeyDown={onKeyDown}
      >
        {children}
      </div>
    );

    // iOS 风格弹窗（安装/卸载后提示需新建会话生效）
    // z-[210]: sharing z-[200] with the QR modal and other body portals would
    // degrade stacking to mount order (the alert only paints on top because it
    // mounts later); one explicit level up keeps the error alert always visible.
    const TsAlert = ({ alert, theme: _theme, onDismiss, onNewChat, onCancelLoading, copy }) => { // eslint-disable-line no-unused-vars -- theme is kept for the existing props contract
      if (!alert.visible && !alert.loading) return null;
      return (
        <div className="fixed inset-0 z-[210] flex items-center justify-center bg-black/40 p-4 backdrop-blur-sm">
          <div
            className="w-[280px] max-w-full rounded-[20px] overflow-hidden shadow-2xl transition-transform duration-200 scale-100 bg-white/95 backdrop-blur-xl dark:bg-[#2C2C2E]"
            style={{ animation: 'tsAlertIn .2s ease-out' }}
          >
            {alert.loading ? (
              <>
                <div className="px-6 py-8 text-center">
                  <div className="flex justify-center mb-4">
                    <div className={`w-6 h-6 rounded-full border-[2.5px] border-t-transparent border-[#007AFF] dark:border-[#0A84FF]`}
                      style={{ animation: 'tsSpinner .8s linear infinite' }} />
                  </div>
                  {/* break-all:容器固定 280px 宽,长路径/长插件名等无空格串须强制断行防溢出 */}
                  <div className={`text-[17px] font-semibold mb-1.5 break-all text-slate-900 dark:text-white`}>
                    {alert.title}
                  </div>
                  {alert.subtitle && (
                    <div className={`text-[13px] leading-relaxed break-all text-slate-500 dark:text-slate-400`}>
                      {alert.subtitle}
                    </div>
                  )}
                </div>
                {alert.cancelable && (
                  <div className={`border-t border-slate-200 dark:border-white/10`}>
                    <button type="button"
                      onClick={() => onCancelLoading && onCancelLoading(alert)}
                      className={`w-full py-3 text-[17px] font-normal text-center transition-colors text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5`}
                    >
                      {copy.cancel}
                    </button>
                  </div>
                )}
              </>
            ) : (
              <>
                <div className="px-6 pt-6 pb-5 text-center">
                  <div className={`text-[17px] font-semibold mb-1.5 break-all text-slate-900 dark:text-white`}>
                    {alert.title}
                  </div>
                  {alert.subtitle && (
                    <div className={`text-[13px] leading-relaxed break-all text-slate-500 dark:text-slate-400`}>
                      {alert.subtitle}
                    </div>
                  )}
                  {!alert.isError && !alert.suppressHint && (alert.showInstallHint || !alert.subtitle) && (
                    <div className={`text-[13px] leading-relaxed text-slate-500 dark:text-slate-400`}>
                      {alert.isInstall ? copy.installHint : copy.removeHint}
                    </div>
                  )}
                </div>
                <div className={`border-t border-slate-200 dark:border-white/10`}>
                  <button type="button"
                    onClick={onDismiss}
                    className="w-full py-3 text-[17px] font-normal text-center transition-colors text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5"
                  >
                    {copy.ok}
                  </button>
                </div>
                {!alert.isError && !alert.suppressNewChat && (
                  <div className={`border-t border-slate-200 dark:border-white/10`}>
                    <button type="button"
                      onClick={onNewChat}
                      className={`w-full py-3 text-[17px] font-semibold text-center transition-colors text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5`}
                    >
                      {copy.newChat}
                    </button>
                  </div>
                )}
              </>
            )}
          </div>
        </div>
      );
    };

    // API Key 配置弹窗（需要 config_fields 的工具安装前弹出）
    const TsConfigDialog = ({ config, onConfirm, onCancel, copy, onOpenError }) => {
      const [values, setValues] = useState({});
      if (!config) return null;
      const fields = config.fields || [];
      // required:false 的字段可留空；required:true 字段必须填写后才能连接。
      const canSubmit = fields.every(f => f.required === false || (values[f.key] || '').trim().length > 0);
      return (
        <ModalBackdrop>
          <div
            className={`w-[300px] max-w-full rounded-[20px] overflow-hidden shadow-2xl bg-white/95 backdrop-blur-xl dark:bg-[#2C2C2E]`}
            style={{ animation: 'tsAlertIn .2s ease-out' }}
          >
            <div className="px-6 pt-6 pb-4 text-center max-h-[70vh] overflow-y-auto">
              <div className={`text-[17px] font-semibold mb-3 text-slate-900 dark:text-white`}>
                {config.configTitle || copy.configTitle(config.name)}
              </div>
              {config.configDescription && (
                <div className={`text-[12px] leading-relaxed mb-3 text-slate-500 dark:text-slate-400`}>
                  {config.configDescription}
                </div>
              )}
              {config.configDocUrl && (
                <button type="button"
                  onClick={() => invokeTauri('open_external_url', { url: config.configDocUrl }).catch(onOpenError)}
                  className={`text-[13px] mb-4 inline-block text-[#007AFF] dark:text-[#0A84FF] hover:underline`}
                >
                  {config.configDocLabel || copy.configDocDefault} →
                </button>
              )}
              {/* 引导链接放最上,不夹在输入框中间 */}
              {/* 所有输入框紧挨着 */}
              {fields.map((field) => (
                <div key={field.key} className="text-left mb-3">
                  {/* biome-ignore lint/a11y/noLabelWithoutControl: field name and input are siblings; the label has no htmlFor target, and switching to span would diverge from the existing structure */}
                  <label className={`text-[13px] font-medium mb-1.5 block text-slate-600 dark:text-slate-300`}>
                    {field.label}
                  </label>
                  <input
                    type={field.secret ? 'password' : 'text'}
                    placeholder={field.placeholder || "sk-..."}
                    value={values[field.key] || ''}
                    onChange={e => setValues(v => ({ ...v, [field.key]: e.target.value }))}
                    className="w-full px-3 py-2 rounded-lg text-[14px] outline-none transition-colors border bg-slate-50 border-slate-200 text-slate-900 placeholder-slate-400 focus:border-[#007AFF] dark:bg-[#1C1C1E] dark:border-[#3A3A3C] dark:text-white dark:placeholder-slate-500 dark:focus:border-[#0A84FF]"
                  />
                  {field.helpText && (
                    <div className={`text-[11px] mt-1 leading-snug text-slate-400 dark:text-slate-500`}>
                      {field.helpText}
                    </div>
                  )}
                </div>
              ))}
            </div>
            <div className={`border-t border-slate-200 dark:border-white/10`}>
              <button type="button"
                onClick={onCancel}
                className={`w-full py-3 text-[17px] font-normal text-center transition-colors text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5`}
              >
                {copy.cancel}
              </button>
            </div>
            <div className={`border-t border-slate-200 dark:border-white/10`}>
              <button type="button"
                onClick={() => canSubmit && onConfirm(values)}
                disabled={!canSubmit}
                className={`w-full py-3 text-[17px] font-semibold text-center transition-colors ${
                  canSubmit
                    ? 'text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5'
                    : 'text-slate-300 dark:text-slate-600'
                }`}
              >
                {fields.length > 0 ? copy.configConnect : copy.configInstall}
              </button>
            </div>
          </div>
        </ModalBackdrop>
      );
    };

    // 上传包展示名/说明编辑弹窗（extra 覆盖，只改 UI 展示；预填当前覆盖值，
    // 留空即清除覆盖回退默认）。调用方按 updateConfirm 同款模式条件挂载，
    // useState 初值即当前覆盖值。错误留在弹窗内联展示（输入保留不丢），
    // maxLength 与后端 64/240 字符上限一致，Escape 关闭与 backdrop 一致。
    const MAX_DISPLAY_NAME_CHARS = 64;
    const MAX_DISPLAY_DESCRIPTION_CHARS = 240;
    // 与后端 is_display_unsafe_char 同一拒绝集（store.rs）：Cc 控制字符（含
    // Tab/换行/DEL/C1，JS 侧用 \p{Cc} 属性转义表达，与 Rust char::is_control
    // 同一 Unicode 类别且不触发 no-control-regex 规则）+ 软连字符 + 零宽字
    // 符 + 行段/段落分隔符 + bidi 控制符 + BOM。只剥 \r\n 的话，表格里复制
    // 的 TSV（含 Tab）等输入仍会前端放行、后端必败——在这里剥掉，保证能输
    // 入的就能保存。
    const DISPLAY_UNSAFE_CHARS = /[\p{Cc}\u00AD\u200B-\u200D\u2028-\u2029\u202A-\u202E\u2066-\u2069\uFEFF]/gu;
    const stripDisplayUnsafe = s => s.replaceAll(DISPLAY_UNSAFE_CHARS, '');
    const TsEditDisplayDialog = ({ dialog, onConfirm, onCancel, copy }) => {
      const [name, setName] = useState(dialog.name || '');
      const [desc, setDesc] = useState(dialog.description || '');
      const [error, setError] = useState(null);
      // 保存进行中：防重复点击双发请求（后端写幂等但避免重复 IPC/刷新）。
      const [saving, setSaving] = useState(false);
      const inputCls = "w-full px-3 py-2 rounded-lg text-[14px] outline-none transition-colors border bg-slate-50 border-slate-200 text-slate-900 placeholder-slate-400 focus:border-[#007AFF] dark:bg-[#1C1C1E] dark:border-[#3A3A3C] dark:text-white dark:placeholder-slate-500 dark:focus:border-[#0A84FF]";
      const handleConfirm = async () => {
        if (saving) return;
        setSaving(true);
        // 关闭/提交由调用方决定：确认失败时返回错误文案，弹窗保留输入。
        try {
          const err = await onConfirm({ name, description: desc });
          if (err) setError(err);
        } catch (e) {
          setError(String(e));
        } finally {
          setSaving(false);
        }
      };
      return (
        <ModalBackdrop
          onClose={onCancel}
          // IME 合成中的 Escape 是「取消候选词」，不能连带关闭整个弹窗丢弃输入
          //（同 textarea 的 Enter 守卫，isImeComposing 为合成中标志）。
          // 这是合成期守卫而非键盘快捷键，useKeyWithClickEvents 只认 key handler，不在此报。
          onKeyDown={e => { if (e.key === 'Escape' && !isImeComposing(e)) onCancel(); }}
        >
          {/* biome-ignore lint/a11y/useKeyWithClickEvents: click-propagation stop layer; keyboard events need no bubbling here */}
          {/* biome-ignore lint/a11y/noStaticElementInteractions: click-propagation stop layer, non-interactive container */}
          <div
            data-testid="edit-display-dialog"
            className={`w-[300px] max-w-full rounded-[20px] overflow-hidden shadow-2xl bg-white/95 backdrop-blur-xl dark:bg-[#2C2C2E]`}
            style={{ animation: 'tsAlertIn .2s ease-out' }}
            onClick={e => e.stopPropagation()}
          >
            <div className="px-6 pt-6 pb-4 text-center max-h-[70vh] overflow-y-auto">
              <div className={`text-[17px] font-semibold mb-3 text-slate-900 dark:text-white`}>
                {copy.editDisplayTitle(dialog.cardTitle || dialog.backendId)}
              </div>
              <div className="text-left mb-3">
                {/* biome-ignore lint/a11y/noLabelWithoutControl: label and input are siblings; adding htmlFor would require a generated id and diverge from the existing dialog structure */}
                <label className={`text-[13px] font-medium mb-1.5 block text-slate-600 dark:text-slate-300`}>
                  {copy.displayNameLabel}
                </label>
                <input
                  data-testid="edit-display-name"
                  type="text"
                  // biome-ignore lint/a11y/noAutofocus: opening the dialog focuses the name input; focus is the rename intent
                  autoFocus
                  maxLength={MAX_DISPLAY_NAME_CHARS}
                  placeholder={copy.displayNamePlaceholder}
                  value={name}
                  onChange={e => setName(stripDisplayUnsafe(e.target.value))}
                  className={inputCls}
                />
              </div>
              <div className="text-left mb-3">
                {/* biome-ignore lint/a11y/noLabelWithoutControl: label and input are siblings; adding htmlFor would require a generated id and diverge from the existing dialog structure */}
                <label className={`text-[13px] font-medium mb-1.5 block text-slate-600 dark:text-slate-300`}>
                  {copy.displayDescriptionLabel}
                </label>
                <textarea
                  data-testid="edit-display-description"
                  rows={3}
                  maxLength={MAX_DISPLAY_DESCRIPTION_CHARS}
                  placeholder={copy.displayDescriptionPlaceholder}
                  value={desc}
                  onChange={e => setDesc(stripDisplayUnsafe(e.target.value))}
                  // 粘贴多行文本会绕过 Enter 拦截（paste 不派发 keydown），留进
                  // 值里就是必败保存——在粘贴处同样剥离（与 onChange 同口径，
                  // 顺带兜住任何残留来源）。
                  onPaste={e => {
                    const text = (e.clipboardData || window.clipboardData)?.getData('text/plain');
                    if (text == null) return;
                    e.preventDefault();
                    // 按码点（Array.from 按 code point 切分）拼接与截断：直接
                    // slice 按 UTF-16 单元会把粘贴位置上的代理对劈成两半（后端
                    // chars() 校验对半个代理报错，报错文案不可读）；长度上限也
                    // 按码点计，与后端 chars().count() 同口径（maxLength 的
                    // UTF-16 计数只影响可输入上限的松紧，不会超后端限）。
                    const clamp = s => [...stripDisplayUnsafe(s)].slice(0, MAX_DISPLAY_DESCRIPTION_CHARS).join('');
                    const pos = e.target.selectionStart ?? e.target.value.length;
                    const head = clamp(e.target.value.slice(0, pos));
                    const tail = e.target.value.slice(e.target.selectionEnd ?? pos);
                    setDesc(clamp(head + clamp(text) + tail));
                  }}
                  // 后端展示说明只接受单行（控制字符校验拒换行），Enter 在此
                  // 只会换来一次必败的保存——直接拦截，避免用户按回车后困惑。
                  // IME 合成中的 Enter 是确认候选词（中/日文输入法），不得拦截。
                  onKeyDown={e => { if (e.key === 'Enter' && !isImeComposing(e)) e.preventDefault(); }}
                  className={`${inputCls} resize-none`}
                />
              </div>
              <div className={`text-[11px] text-left leading-snug text-slate-400 dark:text-slate-500`}>
                {copy.editDisplayHint}
              </div>
              {error && (
                <div data-testid="edit-display-error" className="mt-2 text-left text-[12px] leading-snug text-red-500 dark:text-red-400">
                  {copy.operationFailedWith(error)}
                </div>
              )}
            </div>
            <div className={`border-t border-slate-200 dark:border-white/10`}>
              <button
                type="button"
                onClick={onCancel}
                className={`w-full py-3 text-[17px] font-normal text-center transition-colors text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5`}
              >
                {copy.cancel}
              </button>
            </div>
            <div className={`border-t border-slate-200 dark:border-white/10`}>
              <button
                type="button"
                data-testid="edit-display-save"
                onClick={handleConfirm}
                disabled={saving}
                className={`w-full py-3 text-[17px] font-semibold text-center transition-colors text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5 disabled:opacity-50`}
              >
                {copy.editDisplaySave}
              </button>
            </div>
          </div>
        </ModalBackdrop>
      );
    };

    // Obsidian 连接前探测引导卡：未安装 → 引导下载；没库 / 库丢失 → 引导建库/重开
    const TsObsidianGuide = ({ guide, onCancel, onDownload, onRetry, allowDownload = true, copy }) => {
      if (!guide) return null;
      const COPY = copy.obsidianGuide;
      const c = COPY[guide.state] || COPY.not_installed;
      const btn = (label, on, cls) => (
        <div className={`border-t border-slate-200 dark:border-white/10`}>
          <button type="button" onClick={on} className={`w-full py-3 text-center transition-colors ${cls}`}>{label}</button>
        </div>
      );
      return (
        <ModalBackdrop>
          <div className={`w-[300px] max-w-full rounded-[20px] overflow-hidden shadow-2xl bg-white/95 backdrop-blur-xl dark:bg-[#2C2C2E]`} style={{ animation: 'tsAlertIn .2s ease-out' }}>
            <div className="px-6 pt-6 pb-4 text-center">
              <div className="text-[34px] mb-2">📖</div>
              <div className={`text-[17px] font-semibold mb-2 text-slate-900 dark:text-white`}>{c.title}</div>
              <div className={`text-[13px] leading-relaxed text-slate-500 dark:text-slate-400`}>{!allowDownload && guide.state === 'not_installed' ? COPY.desktopHint : c.body}</div>
            </div>
            {allowDownload && c.primary && btn(c.primary, onDownload, `text-[17px] font-semibold text-[#007AFF] active:bg-slate-100 dark:text-[#0A84FF] dark:active:bg-white/5`)}
            {btn(c.retry, onRetry, `text-[15px] text-slate-600 active:bg-slate-100 dark:text-slate-300 dark:active:bg-white/5`)}
            {btn(copy.cancel, onCancel, `text-[15px] text-slate-400 active:bg-slate-100 dark:text-slate-500 dark:active:bg-white/5`)}
          </div>
        </ModalBackdrop>
      );
    };

    /* eslint-disable sonarjs/cognitive-complexity -- tool store main view (list/detail/install/OAuth flows);legacy view; tracked separately */
    const ToolStoreView = ({ theme, t, onNewChat }) => {
      const storeCopy = t.uiToolStore;
      const detailCopy = t.uiToolDetails;
      // Copy for the read-only builtin plugins page (docs/builtin-toolset-contract.md §3.1);
      // BuiltinPluginCard falls back to the zh dictionary when copy is missing.
      const builtinCopy = t.uiBuiltinPlugins;
      // 数据文件(tool-common.jsx)里技能/分类/精选的中文 label/title/subtitle/desc:
      // 按 localizeTool() 同款 overlay 模式,从 uiToolStore 词条做三语覆盖,数据文件本身不改。
      const storeData = storeCopy.storeData || {};
      const localizeSkill = (s) => {
        const ov = (storeData.skills || {})[s.backendId || s.id];
        return ov ? { ...s, ...ov } : s;
      };
      const externalAuthAvailable = canStartExternalAuth();
      const canMutateToolStore = can('toolStoreMutations');
      const [searchQuery, setSearchQuery] = useState('');
      const [activeCategory, setActiveCategory] = useState('all');
      const [selectedTool, setSelectedTool] = useState(null);
      const [toolStates, setToolStates] = useState({});
      // list_marketplace_tools 原始返回：自定义 MCP（不在内置 tsToolsData 里的）
      // 据此动态合成卡片（安装时显示、卸载后消失），不依赖前端硬编码。
      const [toolBackend, setToolBackend] = useState([]);
      const [toolAuthStates, setToolAuthStates] = useState({});
      // 配套技能 id → 所属 MCP id(由 list_marketplace_tools 的 companion_skills 反建,manifest 单一真源;
      // 映射与安装态无关)。「安装」始终走组合包(装 MCP 联动装技能);卡片安装态/卸载/可见性
      // 按 MCP 是否已装分流,与后端条件认领(skill_owner_package)对齐。
      const [skillToMcp, setSkillToMcp] = useState({});
      const [busyId, setBusyId] = useState(null);
      const busyRef = useRef(null); // 拖放 controller 经 ref 读最新 busyId(闭包不刷新)
      busyRef.current = busyId; // eslint-disable-line react-hooks/refs -- pre-existing render-time ref mirror; the drop controller's canAccept must read the latest busyId synchronously, moving this to an effect would change gating timing (surfaced after connector-flow dedup)
      // 展示编辑弹窗开着时拒绝拖放导入（同经 ref 读最新值）：导入成功会按新包
      // 自动预填并整体替换 editDisplay（key 重挂载），A 包未保存的输入被静默
      // 丢弃——模态弹窗期间拖放应视为不可达输入。声明在 editDisplay 之前仅为
      // 就近聚合 ref，赋值同步在其 useState 声明处。
      const editDisplayRef = useRef(null);
      const [dropActive, setDropActive] = useState(false); // 拖放 overlay 可见性
      // 页面级拖放导入技能包:capture 阶段接管 document,隔离全局附件通道
      // (见 attachment-drop-controller.js;canAccept 经 busyRef 读最新值)。
      useEffect(() => {
        const ctrl = window.PinvouAttachmentDropController;
        if (!ctrl) return;
        return ctrl.install({
          document,
          capture: true,
          canAccept: () => canMutateToolStore && !busyRef.current && !editDisplayRef.current,
          onActiveChange: setDropActive,
          onFiles: handleZipDrop, // eslint-disable-line react-hooks/immutability -- pre-existing forward reference: handleZipDrop is declared later but only invoked from drop events after mount (surfaced after connector-flow dedup)
        });
      // eslint-disable-next-line react-hooks/exhaustive-deps -- drag-drop listener mounts once; canMutateToolStore/handleZipDrop are evaluated at call time through the canAccept/onFiles closures
      }, []);
      const [alert, setAlert] = useState({ visible: false, loading: false, title: '', subtitle: '', isInstall: false, isError: false });
      const oauthRequestRef = useRef({});
      const [configDialog, setConfigDialog] = useState(null); // { backendId, name, fields }
      const storeRootRef = useRef(null);
      const configurationAttemptsRef = useRef(new Map());
      const configurationAttemptCountsRef = useRef(new Map());
      // entryPoint keeps the call convention (all callers pass 'marketplace');
      // the upstream attempt-provenance read is stripped in the open tree.
      // eslint-disable-next-line no-unused-vars -- call-compat param
      const beginToolConfiguration = (tool, _entryPoint = 'marketplace') => {
        if (!tool?.backendId) return null;
        const existing = configurationAttemptsRef.current.get(tool.backendId);
        if (existing) return existing;
        const attemptIndex = (configurationAttemptCountsRef.current.get(tool.backendId) || 0) + 1;
        configurationAttemptCountsRef.current.set(tool.backendId, attemptIndex);
        const attempt = {
          tool,
          operationId: createBehaviorToken('tool-config'),
          attemptIndex,
          // eslint-disable-next-line react-hooks/purity -- timestamped only from install/config event handlers, never during render
          startedAt: Date.now(),
        };
        configurationAttemptsRef.current.set(tool.backendId, attempt);
        return attempt;
      };
      // success keeps the flow callback convention (connector flows and the
      // unmount cleanup pass it); per-success tool-state refresh is stripped
      // in the open tree, so the value is intentionally unread.
      // eslint-disable-next-line no-unused-vars -- call-compat param
      const finishToolConfiguration = (backendId, _success) => {
        const attempt = configurationAttemptsRef.current.get(backendId);
        if (!attempt) return;
        configurationAttemptsRef.current.delete(backendId);
      };
      const openToolDetail = (tool) => {
        setSelectedTool(tool);
      };
      useEffect(() => () => {
        [...configurationAttemptsRef.current.keys()]
          .forEach(backendId => { finishToolConfiguration(backendId, false); });
      }, []);
      const [obsidianGuide, setObsidianGuide] = useState(null); // {backendId,name,state,vault_path} 未安装/没库引导
      const [groupBy, setGroupBy] = useState('type'); // 列表视图主维度:'type'(按类型) | 'business'(按业务)
      const [installedOnly, setInstalledOnly] = useState(false); // 头像入口:只看已安装
      const [skillBackend, setSkillBackend] = useState([]); // list_marketplace_skills 原始返回
      // 按会话模式配置工具可见性（预过滤，与开关正交）：managingVisibility = 编辑态；
      // hiddenByMode = { plain: Set, code: Set }——每个模式被设为「不可见」的包 id。
      const [managingVisibility, setManagingVisibility] = useState(false);
      const [hiddenByMode, setHiddenByMode] = useState({ plain: new Set(), code: new Set() });
      // ref 镜像：setState updater 执行时机不保证同步，后端载荷以 ref 为基准，
      // 与 UI 同一份 prev，快速连续勾选不丢写。
      const hiddenByModeRef = useRef({ plain: new Set(), code: new Set() });
      // 插件指南弹窗：拖入安装说明 + 插件包介绍 + 规范文档下载。
      const [showGuide, setShowGuide] = useState(false);
      // 下载规范文档（桌面端走保存对话框；web 平台无此命令，静默忽略）。
      const downloadSpec = () => {
        invokeTauri('export_plugin_spec').catch(() => {});
      };
      // 回收站：用户上传的插件卸载后进入回收站，可恢复或彻底删除
      // （list 为只读命令，Web 端可看列表；恢复/删除挂 toolStoreMutations 能力门）。
      const [showRecycleBin, setShowRecycleBin] = useState(false);
      // Dedicated builtin-plugins subpage (docs/builtin-toolset-contract.md §3.1):
      // entered from the toolbar "Builtin Plugins" button, rendered fully read-only;
      // it reuses builtinPluginCards (list_marketplace_tools is already fetched when
      // the main list loads — no extra request needed).
      const [showBuiltinPlugins, setShowBuiltinPlugins] = useState(false);
      const [recycledPlugins, setRecycledPlugins] = useState([]);
      // 加载态：进入子页到首包返回之间不得闪「回收站是空的」空态；recycledLoaded
      // 标记首次加载完成（成功或失败都算，失败由 alert 提示），加载中渲染 spinner。
      const [recycledLoading, setRecycledLoading] = useState(false);
      const [recycledLoaded, setRecycledLoaded] = useState(false);
      // 加载失败态：失败时列表空、但渲染「空回收站」文案会与错误提示自相矛盾
      // ——单独标记，子页渲染失败态（重进子页或恢复/彻底删除后的重取会自动重试）。
      const [recycledLoadFailed, setRecycledLoadFailed] = useState(false);
      const [purgeConfirm, setPurgeConfirm] = useState(null); // { id, name }
      // 加载代际守卫：进/出子页、恢复/彻底删除后的重取可能重叠，先发后至的失败
      // 不得覆盖后发成功（否则空回收站会被渲染成失败态 + 假错误提示）。
      const recycledLoadSeqRef = useRef(0);
      const loadRecycledPlugins = () => {
        const seq = ++recycledLoadSeqRef.current;
        setRecycledLoading(true);
        setRecycledLoadFailed(false);
        invokeTauri('list_recycled_plugins').then(list => {
          if (seq !== recycledLoadSeqRef.current) return;
          setRecycledPlugins(Array.isArray(list) ? list : []);
        }).catch((e) => {
          if (seq !== recycledLoadSeqRef.current) return;
          console.error('list_recycled_plugins failed:', e);
          setRecycledLoadFailed(true);
          setAlert({ visible: true, loading: false, title: storeCopy.recycleBinLoadFailed, isInstall: false, isError: true });
        }).finally(() => {
          if (seq !== recycledLoadSeqRef.current) return;
          setRecycledLoading(false);
          setRecycledLoaded(true);
        });
      };
      useEffect(() => {
        if (showRecycleBin) loadRecycledPlugins(); // eslint-disable-line react-hooks/set-state-in-effect -- pre-existing sub-page-entry fetch; loadRecycledPlugins sets loading state by design (surfaced after connector-flow dedup)
      // eslint-disable-next-line react-hooks/exhaustive-deps -- fetch only on sub-page entry; loadRecycledPlugins closes over storeCopy (error copy only), re-creating it must not re-trigger the fetch
      }, [showRecycleBin]);
      // 恢复为已安装：credentials_required=true 表示该插件的 MCP 组件声明了凭据
      // secrets（卸载时已删除），仅还原目录与登记，需提示用户重新填写凭据。
      const handleRestoreRecycled = async (item) => {
        if (!canMutateToolStore || !item || item.package_missing || busyRef.current) return;
        setBusyId(item.id);
        try {
          const res = await invokeTauri('restore_recycled_plugin', { id: item.id });
          await loadBackendState();
          loadRecycledPlugins();
          const name = item.display_name || item.id;
          // isInstall:true → TsAlert 默认副标题为 installHint（「新工具需要在新会话中生效」），
          // 与「恢复为已安装」语义一致；false 会落到 removeHint（「已移除…」），语义相反。
          setAlert({
            visible: true, loading: false,
            title: res && res.credentials_required ? storeCopy.recycleRestoredCredentials(name) : storeCopy.recycleRestored(name),
            isInstall: true, isError: false,
          });
          notifyComposerToolsChanged();
        } catch (e) {
          console.error('restore recycled plugin failed:', e);
          setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(String(e)), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, item.id));
        }
      };
      // 彻底删除：二次确认（沿用更新确认的弹窗模式）后物理删除包文件与回收站条目。
      // Web 只读降级 fail-closed：确认弹窗入口虽由 canMutateToolStore 门控，处理函数
      // 自身同样拒绝（与本文件其它变更处理函数同一纪律）。
      const doPurgeRecycled = async () => {
        if (!canMutateToolStore || !purgeConfirm || busyRef.current) return;
        const { id, name } = purgeConfirm;
        setPurgeConfirm(null);
        setBusyId(id);
        try {
          await invokeTauri('purge_recycled_plugin', { id });
          loadRecycledPlugins();
          setAlert({ visible: true, loading: false, title: storeCopy.recyclePurged(name), isInstall: false, isError: false });
        } catch (e) {
          console.error('purge recycled plugin failed:', e);
          setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(String(e)), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, id));
        }
      };
      // 导出为 zip 插件包：桌面端弹原生保存对话框，返回保存路径=成功；
      // 返回 null=用户取消（静默）；抛错=失败。package_missing 条目目录已不在，禁用导出。
      const handleExportRecycled = async (item) => {
        if (!canMutateToolStore || !item || item.package_missing || busyRef.current) return;
        setBusyId(item.id);
        try {
          const savedPath = await invokeTauri('export_recycled_plugin', { id: item.id });
          if (savedPath) {
            // 标题只放文件名(完整路径在 280px 弹窗里装不下);路径降级为副标题,
            // 由 TsAlert 的 break-all 保证长路径断行不溢出。
            const fileName = pathBasename(savedPath, { fallback: String(savedPath) });
            setAlert({ visible: true, loading: false, title: storeCopy.recycleExported(fileName), subtitle: String(savedPath), isInstall: false, isError: false });
          }
        } catch (e) {
          console.error('export recycled plugin failed:', e);
          setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(String(e)), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, item.id));
        }
      };
      // 已安装卡片「导出」：companion 技能卡先经 skillToMcp 映射为所属包 id（与可见性
      // 写入同口径，包 id 才是后端注册表主键）；提示复用回收站导出的同款模式
      // （标题只放文件名，完整路径进副标题，TsAlert break-all 防溢出）。
      const handleExportInstalled = async (tool) => {
        if (!canMutateToolStore || !tool || !tool.installed || tool.builtin || !tool.backendId || busyRef.current) return;
        const pkgId = skillToMcp[tool.backendId] || tool.backendId;
        setBusyId(tool.backendId);
        try {
          const savedPath = await invokeTauri('export_installed_plugin', { id: pkgId });
          if (savedPath) {
            const fileName = pathBasename(savedPath, { fallback: String(savedPath) });
            setAlert({ visible: true, loading: false, title: storeCopy.recycleExported(fileName), subtitle: String(savedPath), isInstall: false, isError: false });
          }
        } catch (e) {
          console.error('export installed plugin failed:', e);
          setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(String(e)), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, tool.backendId));
        }
      };
      const [visibilityLoaded, setVisibilityLoaded] = useState(false);
      const loadHiddenByMode = () => {
        Promise.all([
          invokeTauri('get_bundle_visibility', { scope: 'plain' }),
          invokeTauri('get_bundle_visibility', { scope: 'code' }),
        ]).then(([plain, code]) => {
          const loaded = { plain: new Set(plain || []), code: new Set(code || []) };
          hiddenByModeRef.current = loaded;
          setHiddenByMode(loaded);
          setVisibilityLoaded(true);
        }).catch(() => {
          // 读失败不静默清空（后端整集覆盖语义下会把用户已配置的可见性规则冲掉）：
          // 保留现有状态并提示；加载成功前勾选入口不可用（二轮评审）。
          setVisibilityLoaded(false);
          setAlert({ visible: true, loading: false, title: storeCopy.visibilityLoadFailed, isInstall: false, isError: true });
        });
      };
      useEffect(() => {
        if (managingVisibility) loadHiddenByMode();
      // eslint-disable-next-line react-hooks/exhaustive-deps -- fetch only at the moment edit mode is entered; loadHiddenByMode is an in-component closure
      }, [managingVisibility]);
      // 勾选/取消某工具在某模式的可见性：checked = 可见。
      const toggleModeVisibility = (id, mode, checked) => {
        if (!canMutateToolStore || !visibilityLoaded || !id) return;
        // 可见性按包 id 落库（后端 save_hidden_bundles_for 经 to_package_id 归一为包
        // id，scope.rs；读回经 normalize_stored_pkg_ids 按当前认领再归一）：companion
        // 技能卡（government-writing→gongwen 等）在 MCP 已装时映射为所属包 id；
        // MCP 未装（技能独立态）时按技能 id 直接落库——与后端条件认领同口径。
        const companionMcpId = skillToMcp[id];
        const companionBs = companionMcpId ? bundleStates[companionMcpId] : null;
        const companionInstalled = companionMcpId
          ? (companionBs ? companionBs.installed : !!toolStates[companionMcpId])
          : false;
        const pkgId = companionInstalled ? companionMcpId : id;
        const prev = hiddenByModeRef.current;
        const next = new Set(prev[mode] || []);
        // 恢复可见时同时删包 id 与原始技能 id：兼容历史版本按独立技能 id 落库的
        // hidden 条目（未装→装边界），该条目随本次整集写回被后端归一清理。
        if (checked) { next.delete(pkgId); next.delete(id); } else next.add(pkgId);
        const nextState = { ...prev, [mode]: next };
        hiddenByModeRef.current = nextState;
        setHiddenByMode(nextState);
        invokeTauri('set_bundle_visibility', { bundleIds: [...next], scope: mode })
          .catch((e) => {
            // 写失败：回滚本地勾选态（重读后端为基准）并提示，不静默吞错（三轮评审）。
            loadHiddenByMode();
            setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(String(e)), isInstall: false, isError: true });
          });
      };
      // bundle_readiness 统一取数（Phase 2 第八刀，§3.3）：逐连接器 status 命令
      // （feishu/wecom/dingtalk/tmeet/ima_status）的前端调用全部移除，installed /
      // ready / actions 均来自统一命令。CLI/ima 的「已连接」= ready（授权现算）。
      const [bundleStates, setBundleStates] = useState({}); // bundleId → BundleReadinessResult
      // 空 actions 视为「无动作数据」回退旧分支（后端实现对每个状态至少下发一个
      // 动作，空数组只可能是异常中间态——不能让卡片没有按钮）。
      const actionsOf = (bs) => (bs && Array.isArray(bs.actions) && bs.actions.length > 0 ? bs.actions : undefined);
      const feishuConnected = !!bundleStates.feishu?.ready;
      const wecomConnected = !!bundleStates.wecom?.ready;
      const dingtalkConnected = !!bundleStates.dingtalk?.ready;
      const tmeetConnected = !!bundleStates.tmeet?.ready;
      const imaConnected = !!bundleStates.ima?.ready;
      // 飞书连接流程状态机（取代旧阻塞式扫码浮层）：null=idle
      // { phase:'running'|'qr'|'error'|'done', steps:{runtime,cli,connect,qr}, active, pct, sec, log, err, qr, qrUrl, qrPhase }
      const [feishuFlow, setFeishuFlow] = useState(feishuConn.flow); // 从跨视图 store 水合：切走再回来不丢进度

      // 企业微信(CLI 路线)连接流程卡(跨视图水合);连接态由 bundleStates 派生(见上)。
      // 扫码弹窗不单独存 state:直接由流程态派生(phase==='qr' 时弹出,渲染 wecomFlow.qr/qrUrl)。
      const [wecomFlow, setWecomFlow] = useState(wecomConn.flow); // 企微连接流程卡(跨视图水合)

      // 钉钉(CLI 路线)连接流程卡;连接态由 bundleStates 派生
      const [dingtalkFlow, setDingtalkFlow] = useState(dingtalkConn.flow);

      // 腾讯会议(CLI 路线)连接流程卡;连接态由 bundleStates 派生
      const [tmeetFlow, setTmeetFlow] = useState(tmeetConn.flow);

      // 从后端加载已安装状态 + 统一 readiness（Phase 2 第八刀：逐连接器 status
      // 命令退役，installed/ready/actions 统一经 bundle_readiness 取数）。
      // 前置声明在所有订阅副作用之前（它们在事件回调里调用本函数）。
      const loadBackendState = async () => {
        // 提升为函数级声明：下方 readiness 批量取数（独立的内层 try）也要用
        // 本次刚拉回的 list——try 块内 const 出了块就是 ReferenceError，整个
        // readiness 批次会被内层 catch 静默吞掉（eslint no-undef 能钉住）。
        let list = [];
        try {
          const fetched = await invokeTauri('list_marketplace_tools');
          list = Array.isArray(fetched) ? fetched : [];
          const states = {};
          // 配套技能 → 所属 MCP：shared/companion-packages.js 单一真源（与
          // 场景可用性自愈共用，manifest companion_skills 反建）。映射与安装
          // 态无关：组合包语义要求 companion 卡的「安装」始终路由到所属 MCP
          // （装 MCP 联动装技能）；「卸载」与卡片安装态在下游按 MCP 是否已装
          // 分流（MCP 已装 → 包级卸载；仅技能独立已装 → 技能级卸载，后端
          // uninstall 按实际物理位置删除，G3）。
          const s2m = companionPackageMap(list);
          list.forEach(t => {
            states[t.id] = t.installed;
          });
          setToolStates(states);
          setSkillToMcp(s2m);
          setToolBackend(list);
          const authEntries = await Promise.all(tsToolsData
            .filter(tool => tool.oauthMcp && tool.backendId)
            .map(async (tool) => {
              try {
                const status = await invokeTauri('get_marketplace_tool_auth_status', { toolId: tool.backendId });
                return [tool.backendId, status];
              } catch (err) {
                console.error('get_marketplace_tool_auth_status failed:', tool.backendId, err);
                return null;
              }
            }));
          setToolAuthStates(prev => {
            const next = { ...prev };
            authEntries.filter(entry => entry != null).forEach(([id, status]) => { next[id] = status; });
            return next;
          });
        } catch (e) {
          console.error('list_marketplace_tools failed:', e);
        }
        let skillList = [];
        try {
          const skills = await invokeTauri('list_marketplace_skills');
          skillList = Array.isArray(skills) ? skills : [];
          setSkillBackend(skillList);
        } catch (e) {
          console.error('list_marketplace_skills failed:', e);
        }
        // 统一 readiness 批量取数：未知包（companion 被认领后不再独立成包等）
        // 单条失败只记日志、该包回退旧来源（list_marketplace_* 的状态位）。
        try {
          // 上传 MCP/组合包不在 tsToolsData（内置）也不在 skillList（技能），
          // 但 edit_display 动作下发与卡面展示名覆盖都来自 bundle_readiness，
          // 必须并入批量取数（否则上传 MCP 卡永远拿不到 actions/覆盖值）。
          // 用本次刚拉回的 list（而非 toolBackend state）：闭包里的 state 是
          // 渲染时快照，首挂载/刚上传后为空 → 上传 MCP 卡漏批直到下次无关刷新。
          const customToolIds = (Array.isArray(list) ? list : [])
            .map(x => x.id)
            .filter(id => id && tsToolsData.every(t => t.backendId !== id));
          // 三源并集去重（组合包 mcpId 可能同时进 tool/skill 列表）
          const ids = [...new Set([
            ...tsToolsData.map(x => x.backendId).filter(Boolean),
            ...customToolIds,
            ...skillList.map(x => x.id),
          ])];
          const entries = await Promise.all(ids.map(async (id) => {
            try {
              return [id, await invokeTauri('bundle_readiness', { bundleId: id })];
            } catch (err) {
              console.error('bundle_readiness failed:', id, err);
              return null;
            }
          }));
          setBundleStates(Object.fromEntries(entries.filter(Boolean)));
        } catch (e) {
          console.error('bundle_readiness batch failed:', e);
        }
      };

      useEffect(() => {
        loadBackendState();
      }, []);

      // 订阅跨视图 store：把 store 状态镜像进本组件渲染，并在完成/失败时做组件级收尾
      // (alert dialog, connection-state refresh). The real listeners/stopwatch live in the module-level conn singleton, surviving view switches.
      // consentSyncFailed latches a post-auth connect failure (consent persist OR skill enable —
      // both leave the backend fail-closed) so the connected banner cannot claim
      // enabled-by-default over it (round-3 review, round-6 review P2).
      const feishuConsentSyncFailed = useConnectorFlowSubscription({ enabled: externalAuthAvailable, conn: feishuConn, ensureListeners: ensureFeishuListeners, setFlow: setFeishuFlow, detailCopy, setBusyId, loadBackendState, setAlert, doneTitle: storeCopy.connectedTool(storeCopy.toolNames.feishu), toolId: 'feishu', finishToolConfiguration, doneSettlesLater: true });

      // 订阅企业微信 store(镜像飞书):镜像进渲染 + 完成/失败收尾
      const wecomConsentSyncFailed = useConnectorFlowSubscription({ enabled: externalAuthAvailable, conn: wecomConn, ensureListeners: ensureWecomListeners, setFlow: setWecomFlow, detailCopy, setBusyId, loadBackendState, setAlert, doneTitle: storeCopy.connectedTool(storeCopy.toolNames.wecom), toolId: 'wecom', finishToolConfiguration, doneSettlesLater: true });

      // 订阅钉钉 store(镜像企微):镜像进渲染 + 完成/失败收尾
      const dingtalkConsentSyncFailed = useConnectorFlowSubscription({ enabled: externalAuthAvailable, conn: dingtalkConn, ensureListeners: ensureDingtalkListeners, setFlow: setDingtalkFlow, detailCopy, setBusyId, loadBackendState, setAlert, doneTitle: storeCopy.connectedTool(storeCopy.toolNames.dingtalk), toolId: 'dingtalk', finishToolConfiguration });

      // Subscribe to the tmeet store (mirrors the dingtalk one): mirror into rendering + done/failure finalization (done toast uses a dedicated phrase)
      const tmeetConsentSyncFailed = useConnectorFlowSubscription({ enabled: externalAuthAvailable, conn: tmeetConn, ensureListeners: ensureTmeetListeners, setFlow: setTmeetFlow, detailCopy, setBusyId, loadBackendState, setAlert, doneTitle: detailCopy.actions.connectedTmeet, toolId: 'tmeet', finishToolConfiguration });

      // 合并后端安装状态到 mock 数据（含 Official 专属连接器的已连接状态）。
      // 业务分类直接取条目数据 category(tool-common.jsx 已落业务类 id),不再按 id 硬编码映射。
      const builtinTools = tsToolsData.map(baseTool => localizeTool(baseTool, t)).map(t => {
        const authState = t.oauthMcp && t.backendId ? toolAuthStates[t.backendId] : null;
        // 统一 readiness（刀8）：CLI/ima 卡的「已连接」= ready；其余包 = installed
        // （BundleStore 真相源）。readiness 缺失（未知包/取数失败）回退旧来源。
        const bs = t.backendId ? bundleStates[t.backendId] : null;
        // 功能事实（刀9）：版本号与配置弹窗字段定义切后端 bundle 源——版本取
        // lock 表钉住值（飞书从腐化的 v1.0.56 修正为 1.0.65）；tmeet（npm 自报）/
        // ima（无版本概念）后端为空时回退 overlay。desc/category 维持 overlay：
        // desc 已由 uiToolDetails 三语本地化，category 的 manifest 中文词汇与前端
        // 分组 id 不兼容（统一词汇属后续清理）。
        const bf = bs && bs.bundle ? bs.bundle : null;
        // 可导出性跟随后端（list_marketplace_tools.exportable）：预置目录包 false
        // —— 后端 export_installed_plugin 对 catalog id 一律拒绝，按钮不隐藏必然报错。
        const tb = t.backendId ? toolBackend.find(x => x.id === t.backendId) : null;
        return {
          ...t,
          exportable: tb ? tb.exportable !== false : true,
          version: bf && bf.version ? `v${String(bf.version).replace(/^v/i, '')}` : t.version,
          configFields: mergeConfigFields(bf ? bf.config_fields : null, t.configFields),
          logoSrc: THIRD_PARTY_TOOL_LOGOS[t.backendId] || THIRD_PARTY_TOOL_LOGOS[t.id] || null,
          installed: t.feishuCli
            ? feishuConnected
            : t.wecomCli
            ? wecomConnected
            : t.dingtalkCli
            ? dingtalkConnected
            : t.tmeetCli
            ? tmeetConnected
            : t.imaOpenapi
            ? imaConnected
            : t.oauthMcp
            ? authState?.status === 'connected'
            : (t.backendId ? (bs ? bs.installed : (toolStates[t.backendId] || false)) : false),
          authStatus: authState?.status || 'not_installed',
          authMessage: authState?.message || '',
          mcpConfigured: !!authState?.mcp_configured,
          oauthTokenPresent: !!authState?.oauth_token_present,
          // OAuth MCP 暂不下发 actions（后端 ready 未纳入 token 态），走 TsActionBtn
          // 旧分支；其余包动作驱动渲染。
          actions: t.oauthMcp ? undefined : actionsOf(bs),
          // ima 连接器卡认领 ima-skills(不单独成卡):其可更新态挂在连接器卡上,
          // 更新时映射回 update_marketplace_skill('ima-skills')(见 handleSkillUpdate)。
          updateAvailable: t.imaOpenapi
            ? !!(skillBackend.find(x => x.id === 'ima-skills') || {}).update_available
            : false,
        };
      });
      // 自定义 MCP（不在内置 tsToolsData 里的后端条目）动态合成卡片：安装时显示、
      // 卸载后从 list_marketplace_tools 消失，不依赖前端硬编码。展示文案走 i18n
      // overlay（localizeTool，按 backendId 三语覆盖），后端 name/desc 兜底。
      // userUploaded 以后端 source 为准：仅 upload（用户上传包）卸载进回收站；
      // preset（市场预置/手写自定义 MCP 迁移登记）卸载保留目录、不进回收站；
      // source 缺失（旧后端）取 false——宁可少提示「移入回收站」，不说谎。
      const customMcpTools = toolBackend
        // Builtin plugins (docs/builtin-toolset-contract.md §3.1, via the shared
        // isBuiltinPlugin judgement) stay out of the regular store card flow —
        // builtinPluginCards below renders them as a separate read-only section
        // (visibility: system semantics).
        .filter(x => !isBuiltinPlugin(x) && tsToolsData.every(t => t.backendId !== x.id))
        .map(x => {
          const bs = bundleStates[x.id] || null;
          // 卡面标题/说明优先取 readiness bundle 的生效值（后端已应用 extra
          // 展示名/说明覆盖）；无 readiness 回退 list_marketplace_tools 现状。
          const bf = (bs && bs.bundle) || null;
          const base = {
            id: 'mcp-' + x.id, backendId: x.id, title: (bf && bf.name) || x.name || x.id, subtitle: '',
            category: 'other', type: (storeCopy.typeLabels || {}).mcp || 'MCP Server', mcpServer: true,
            version: x.version ? `v${String(x.version).replace(/^v/i, '')}` : '—',
            latency: storeCopy.localLatency, desc: (bf && bf.description) || x.description || '',
            icon: Server, color: 'bg-gradient-to-b from-slate-400 to-slate-600',
            installed: bs ? bs.installed : !!x.installed,
            authRequired: false, userUploaded: x.source === 'upload',
            exportable: x.exportable !== false,
            actions: actionsOf(bs),
          };
          return localizeTool(base, t);
        });
      const tools = [...builtinTools, ...customMcpTools];
      // Builtin plugins section data (docs/builtin-toolset-contract.md §3.1 read-only
      // audit window): entries matching the shared isBuiltinPlugin judgement form a
      // separate section, excluded from the regular card flow / search / category
      // filters (visibility: system semantics). The displayed facts (mcp_tools tool
      // list, security level, data access scopes, bundle version) all come from
      // list_marketplace_tools; name/description go through the existing
      // localizeTool overlay.
      const builtinMcpCards = toolBackend
        .filter(isBuiltinPlugin)
        .map(x => localizeTool({
          id: 'builtin-' + x.id, backendId: x.id, builtin: true,
          title: x.name || x.id, subtitle: '', desc: x.description || '',
          icon: Package, color: 'bg-gradient-to-b from-slate-400 to-slate-600',
          securityLevel: x.security_level || null,
          dataAccess: Array.isArray(x.data_access) ? x.data_access : [],
          mcpTools: Array.isArray(x.mcp_tools) ? x.mcp_tools : [],
          bundleVersion: x.bundle_version ? String(x.bundle_version).replace(/^v/i, '') : null,
        }, t));
      // Builtin skills (visual design is the only builtin === true entry in
      // tsSkillsData) also live on the builtin-plugins page: the store keeps its
      // feature card (that is its entry point); this page is the transparency
      // window. A skill is a pure prompt capability — no tool list / security
      // level / data access — so it declares facts with a kind row and a version
      // row. Copy goes through the same overlay as the store skill cards
      // (localizeSkill → uiToolStore.storeData.skills, keyed by the backendId
      // 'visual-design'), so en/ja render the localized title/subtitle/desc/
      // version.
      const builtinSkillCards = tsSkillsData
        .filter(x => x.builtin === true)
        .map(x => {
          const s = localizeSkill(x);
          return {
            ...s, id: 'builtin-skill-' + x.id,
            kindLabel: (storeCopy.typeGroups || {})[String(s.type).toLowerCase()] || s.type,
            versionText: s.version || null,
          };
        });
      const builtinPluginCards = [...builtinMcpCards, ...builtinSkillCards];
      // 按 backendId 取已 localize 的工具卡;兜底分支也走 localizeTool,避免 en/ja 下漏出中文原文。
      const findLocalizedTool = (backendId) =>
        tools.find(x => x.backendId === backendId) || localizeTool(tsToolsData.find(x => x.backendId === backendId), t);
      const isToolVisibleOnPlatform = (tool) => (
        externalAuthAvailable
        || !isRestrictedExternalAuthTool(tool)
        || !!tool.installed
      );
      // 技能卡 = 预置(静态卡合并安装状态) + companion 技能(后端数据合成) + 用户上传
      const presetSkills = tsSkillsData.map(localizeSkill).map(s => {
        if (s.builtin) return { ...s, installed: true };
        // 有配套 MCP 的技能(公文=gongwen,manifest companion_skills 声明)→ 跟随该 MCP 工具态;
        // 否则读统一 readiness(store 真相源),缺失回退技能后端。
        // 可更新态始终读技能后端(内容与嵌入资源比对),与安装态来源无关。
        const be = skillBackend.find(x => x.id === s.backendId);
        const updateAvailable = !!(be && be.update_available);
        const mcpId = skillToMcp[s.backendId] || null;
        if (mcpId) {
          const mcpBs = bundleStates[mcpId];
          const mcpInstalled = mcpBs ? mcpBs.installed : !!toolStates[mcpId];
          // 安装态：MCP 或技能任一已装即显示已装（G3：独立安装的 companion
          // 技能可见可管）。动作与安装态同源拆分：MCP 已装、或两者皆未装（安装
          // 入口始终路由到所属 MCP 包）走包级 readiness——配置字段（配置/连接
          // 按钮）只有包级 readiness 知道；仅技能独立已装（G3 混合态）改走技能级
          // readiness 给出卸载入口，与 handleAction 的技能级卸载分流一致。
          const skillBs = s.backendId ? bundleStates[s.backendId] : null;
          const skillInstalled = skillBs ? skillBs.installed : (be ? be.installed : false);
          return {
            ...s,
            installed: mcpInstalled || skillInstalled,
            updateAvailable,
            actions: (!mcpInstalled && skillInstalled) ? actionsOf(skillBs) : actionsOf(mcpBs),
          };
        }
        const bs = s.backendId ? bundleStates[s.backendId] : null;
        return {
          ...s,
          installed: bs ? bs.installed : (be ? be.installed : false),
          updateAvailable,
          actions: actionsOf(bs),
        };
      });
      // 后端技能卡合成(统一路径):预置技能中无静态卡的(公文/PPT/可视化等)由
      // list_marketplace_skills 数据合成——真实预置技能取代前端空壳卡,
      // 展示文案走 i18n overlay(localizeSkill),精选位图片/版式走 tsSkillFeaturedAssets,
      // 安装态:有配套 MCP(companion 声明)跟随 MCP 工具态,纯技能读后端 installed。
      const staticSkillIds = new Set(tsSkillsData.map(s => s.backendId).filter(Boolean));
      // 已被非 MCP 连接器认领的技能不再单独成卡:ima-skills 归 ima 连接器包(后端注册表 V5 预认领;
      // ima 非 MCP、不在 companion_skills 反建范围),其连接器卡即包卡,避免「一个产品两张卡」。
      const CONNECTOR_CLAIMED_SKILLS = new Set(['ima-skills']);
      const companionSkillCards = skillBackend
        .filter(x => !x.user_uploaded && !staticSkillIds.has(x.id) && !CONNECTOR_CLAIMED_SKILLS.has(x.id))
        .map(x => {
          const mcpId = skillToMcp[x.id] || null;
          // 可导出性跟随所属包（与 handleExportInstalled 的 skillToMcp 包级映射同口径）：
          // 预置目录包 exportable=false，按钮不隐藏则详情页点击必被后端拒绝。无配套
          // MCP 的合成卡是纯预置技能——预置技能名受导入通道冲突保护，导出的 zip 无法
          // 重新导入，同样不导出（后端 export_installed_plugin 对预置技能名同口径拒绝）。
          const ownerExportable = mcpId
            ? (toolBackend.find(b => b.id === mcpId) || {}).exportable !== false
            : false;
          // 组合包卡的业务分类跟随配套 MCP(公文=gongwen→docs;pptx 连接器卡已删,元数据在 tsToolWelcomeData)
          const mcpEntry = mcpId
            ? (tsToolsData.find(t => t.backendId === mcpId) || tsToolWelcomeData.find(t => t.backendId === mcpId))
            : null;
          // 安装态：MCP 或技能任一已装即显示已装（G3：独立安装的 companion
          // 技能可見、可卸载）。动作与安装态同源拆分：MCP 已装、或两者皆未装
          // （安装入口始终路由到所属 MCP 包）走包级 readiness——配置/连接按钮
          // 依赖包级配置字段（如腾讯文档 Token），技能级 readiness 给不出；仅
          // 技能独立已装（G3 混合态）改走技能级 readiness 给出卸载入口，
          // 与 handleAction 的技能级卸载分流一致。
          const mcpBs = mcpId ? bundleStates[mcpId] : null;
          const skillBs = bundleStates[x.id];
          const mcpInstalled = mcpId ? (mcpBs ? mcpBs.installed : !!toolStates[mcpId]) : false;
          const skillInstalled = skillBs ? skillBs.installed : !!x.installed;
          return localizeSkill({
            id: 'mcp-skill-' + x.id, backendId: x.id, title: x.title, subtitle: x.subtitle || '',
            // 有配套 MCP(companion)的卡 = 工具包:徽标与分组归 bundle,安装态跟随 MCP。
            // 业务类 category 跟随 companion MCP(mcpEntry 查 tsToolsData/tsToolWelcomeData);
            // 查不到 MCP 或其无 category 时标 'skill'——仅作类型维度标记
            // (getToolTypeGroup 据此归 Skill 组),业务维度由 getToolBusinessGroup
            // 落「其他」(初步设计,见 tool-common 注释)。
            category: mcpEntry ? (mcpEntry.category || 'skill') : 'skill',
            type: mcpId ? ((storeCopy.typeLabels || {}).bundle || 'Bundle') : ((storeCopy.typeLabels || {}).skill || 'Skill'),
            companionBundle: !!mcpId,
            exportable: ownerExportable,
            version: '—', latency: storeCopy.localLatency, desc: x.description || '',
            icon: tsSkillIconByName[x.icon] || Package, color: x.color || 'bg-gradient-to-b from-slate-400 to-slate-600',
            installed: mcpId ? (mcpInstalled || skillInstalled) : skillInstalled,
            updateAvailable: !!x.update_available,
            actions: mcpId
              ? ((!mcpInstalled && skillInstalled) ? actionsOf(skillBs) : actionsOf(mcpBs))
              : actionsOf(skillBs),          });
        });
      const uploadedSkills = skillBackend.filter(x => x.user_uploaded).map(x => ({
        id: 'up-' + x.id, backendId: x.id, title: x.title, subtitle: x.subtitle || storeCopy.uploadedSkill,
        // 用户上传技能无业务归属元数据,业务分组落「其他」;类型分组仍按 userUploaded 归 Skill。
        category: 'other', type: (storeCopy.typeLabels || {}).skill || 'Skill', version: '—', latency: storeCopy.localLatency, desc: x.description || '',
        icon: Package, color: 'bg-gradient-to-b from-slate-400 to-slate-600', installed: true, userUploaded: true,
        actions: actionsOf(bundleStates[x.id]),
      }));
      const skillCards = [...presetSkills, ...companionSkillCards, ...uploadedSkills];

      // 双维度分组:主维度(groupBy)决定二级筛选集合,另一维度决定下方分区(section)。
      // 含 companion_skills 的 MCP = 工具包(skillToMcp 的值即其 id,manifest 反建,单一真源)。
      const bundleMcpIds = Object.values(skillToMcp);
      // 组合包的 MCP 连接器卡不进列表:包由 companion 合成卡唯一代表(取代已删的 LOCAL_TOOLS 硬编码)。
      // 条目数据仍保留在 tsToolsData(详情/安装/配置流程经 findLocalizedTool 消费)。
      const connectorTools = tools.filter(t => !bundleMcpIds.includes(t.backendId) && isToolVisibleOnPlatform(t));
      const listItems = [...connectorTools, ...skillCards]; // 连接器 + 技能全放一起
      // 搜索全局:有搜索词时跨「连接器 + 全部技能」检索,不受分类限制(「我的工具」内搜索仍限已安装)
      const searching = searchQuery.trim() !== '';
      const isLaunchedTool = tool => !!tool.backendId || !!tool.builtin || !!tool.userUploaded;
      const typeGroupOf = tool => getToolTypeGroup(tool, bundleMcpIds);
      const catLabel = id => (storeData.categories || {})[id] || (tsCategories.find(c => c.id === id) || {}).label || id;
      const typeLabel = id => ((storeCopy.typeGroups || {})[id]) || id;
      const primaryGroupOf = groupBy === 'type' ? typeGroupOf : getToolBusinessGroup;
      const sectionGroupOf = groupBy === 'type' ? getToolBusinessGroup : typeGroupOf;
      // 业务分区顺序即 TOOL_BUSINESS_GROUPS('skill' 已不再是业务分组——仅标 'skill'
      // 的条目由 getToolBusinessGroup 落 'other';类型维度仍有 Skill 组)。
      const sectionOrder = groupBy === 'type' ? TOOL_BUSINESS_GROUPS : TOOL_TYPE_GROUPS;
      const sectionLabelOf = groupBy === 'type' ? catLabel : typeLabel;
      // 二级筛选 chips:第一项恒为「全部」,其余只展示当前列表里有内容的组。
      // eslint-disable-next-line react-hooks/exhaustive-deps -- groupChips is rebuilt on every render; using it as the dep of the effect below is the existing contract, and useMemo would change list render behavior
      const groupChips = [{ id: 'all', label: catLabel('all') },
        ...(groupBy === 'type' ? TOOL_TYPE_GROUPS : TOOL_BUSINESS_GROUPS)
          .map(id => ({ id, label: groupBy === 'type' ? typeLabel(id) : catLabel(id) }))
          .filter(chip => listItems.some(tool => primaryGroupOf(tool) === chip.id))];
      const filteredTools = listItems.filter(tool => {
        // 即将上线占位卡(无 backendId)在「仅显示已安装」下隐藏；其余照常检索、进分区。
        if (!isLaunchedTool(tool) && installedOnly) return false;
        const q = searchQuery.toLowerCase();
        const matchesSearch = tool.title.toLowerCase().includes(q) || (tool.desc || '').toLowerCase().includes(q);
        const matchesCategory = searching || activeCategory === 'all' || primaryGroupOf(tool) === activeCategory;
        const matchesInstalled = !installedOnly || tool.installed;
        return matchesSearch && matchesCategory && matchesInstalled;
      }).sort((a, b) => {
        // 已上线(有 backendId 或内置)排在未上线(即将上线)之前
        const onA = !!a.backendId || !!a.builtin, onB = !!b.backendId || !!b.builtin;
        if (onA !== onB) return onA ? -1 : 1;
        if (a.installed && !b.installed) return -1;
        if (!a.installed && b.installed) return 1;
        return 0;
      });
      // 分区:非搜索即分区(仅显示已安装仍保持原分区视图,只是过滤到已装条目)。组内沿用 filteredTools 排序。
      const sectioned = !searching;
      // 即将上线占位卡(无 backendId)单拎到独立栏，不参与类型/业务分组。
      const upcomingTools = filteredTools.filter(t => !isLaunchedTool(t));
      const launchedTools = filteredTools.filter(t => isLaunchedTool(t));
      const listSections = [];
      if (sectioned) {
        const buckets = new Map();
        launchedTools.forEach(tool => {
          const key = sectionGroupOf(tool);
          if (!buckets.has(key)) buckets.set(key, []);
          buckets.get(key).push(tool);
        });
        sectionOrder.forEach(key => {
          if (buckets.has(key)) listSections.push({ id: key, label: sectionLabelOf(key), items: buckets.get(key) });
          buckets.delete(key);
        });
        buckets.forEach((items, key) => { listSections.push({ id: key, label: sectionLabelOf(key), items }); });
        if (upcomingTools.length) {
          listSections.push({ id: 'upcoming', label: typeLabel('upcoming'), items: upcomingTools });
        }
      }
      // 左侧二级分类快速导航 = 分区列表（含「即将上线」独立栏）。
      const navSections = sectioned ? listSections : [];
      const scrollToSection = (id) => {
        // getElementById matches the raw id literally; querySelector('#...') would need CSS
      // escaping for generated keys — unicorn/prefer-query-selector.
      // eslint-disable-next-line unicorn/prefer-query-selector
      document.getElementById(`store-section-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      };
      useEffect(() => {
        if (!installedOnly && !searching && activeCategory !== 'all' && groupChips.every(chip => chip.id !== activeCategory)) {
          setActiveCategory('all'); // eslint-disable-line react-hooks/set-state-in-effect -- pre-existing category reset when the active chip disappears from the list (surfaced after connector-flow dedup)
        }
      }, [activeCategory, installedOnly, searching, groupChips]);

      const beginOAuthRequest = (backendId) => {
        // OAuth 请求关联 ID 需不可预测，避免用 Math.random()（CodeQL js/insecure-randomness）。
        const randomHex = Array.from(
          window.crypto.getRandomValues(new Uint8Array(8)),
          (b) => b.toString(16).padStart(2, '0'),
        ).join('');
        const requestId = `${Date.now()}-${randomHex}`; // eslint-disable-line react-hooks/purity -- invoked from event handlers, not during render; timestamp is the request correlation id by design (surfaced after connector-flow dedup)
        oauthRequestRef.current[backendId] = requestId;
        return requestId;
      };

      const isCurrentOAuthRequest = (backendId, requestId) => (
        !!requestId && oauthRequestRef.current[backendId] === requestId
      );

      const clearOAuthRequest = (backendId, requestId) => {
        if (isCurrentOAuthRequest(backendId, requestId)) {
          delete oauthRequestRef.current[backendId];
        }
      };

      useEffect(() => () => {
        const activeRequests = Object.entries(oauthRequestRef.current);
        oauthRequestRef.current = {};
        activeRequests.forEach(([toolId, requestId]) => {
          invokeTauri('cancel_marketplace_tool_oauth_login', { toolId, requestId })
            .catch(err => console.error('cancel marketplace oauth on unmount failed:', err));
        });
      }, []);

      const cancelOAuthLoading = async (activeAlert) => {
        const backendId = activeAlert?.toolId;
        const requestId = activeAlert?.requestId;
        if (!backendId || !isCurrentOAuthRequest(backendId, requestId)) return;
        finishToolConfiguration(backendId, false);
        setAlert(prev => ({
          ...prev,
          cancelable: false,
          subtitle: storeCopy.stoppingAuth,
        }));
        try {
          await invokeTauri('cancel_marketplace_tool_oauth_login', {
            toolId: backendId,
            requestId,
          });
          if (isCurrentOAuthRequest(backendId, requestId)) {
            const tool = findLocalizedTool(backendId);
            const name = tool ? tool.title : backendId;
            clearOAuthRequest(backendId, requestId);
            // 只释放自己的槽位:取消期间别的操作可能已接手 busyId(同 releaseBusy)。
            setBusyId(busy => releaseBusy(busy, backendId));
            const outcome = resolveOAuthInstallOutcome(
              name,
              { status: 'cancelled', message: storeCopy.authWaitCancelled },
              {
                installed: true,
                mcp_configured: true,
                oauth_required: true,
                oauth_token_present: false,
                status: 'config_installed_auth_pending',
              },
              storeCopy.oauthOutcome
            );
            setToolAuthStates(prev => ({ ...prev, [backendId]: outcome.authState }));
            setAlert({ ...outcome.alert, toolId: backendId });
            if (selectedTool && selectedTool.backendId === backendId) {
              setSelectedTool(prev => ({ ...prev, ...outcome.selectedToolPatch }));
            }
          }
        } catch (err) {
          console.error('cancel_marketplace_tool_oauth_login failed:', err);
          if (isCurrentOAuthRequest(backendId, requestId)) {
            setAlert(prev => ({
              ...prev,
              cancelable: true,
              subtitle: storeCopy.cancelFailed,
            }));
          }
        }
      };

      // 执行安装（已拿到 config 或无需 config）
      const doInstall = async (backendId, userConfig) => {
        if (!canMutateToolStore || busyRef.current) return;
        const t = findLocalizedTool(backendId);
        if (!externalAuthAvailable && isRestrictedExternalAuthTool(t)) return;
        const name = t ? t.title : backendId;
        const hasConfig = Boolean(t?.configFields?.length);
        const hasPipDeps = !hasConfig; // 无 config 的本地工具可能有 pip deps
        const oauthServerName = t?.oauthMcp ? oauthServerNameForTool(t) : null;
        if (t?.oauthMcp && !oauthServerName) {
          setAlert({ visible: true, loading: false, title: storeCopy.oauthConfigError, subtitle: storeCopy.oauthNoServerName(name), isInstall: false, isError: true });
          return;
        }
        const tracksConfiguration = hasConfig || Boolean(t?.oauthMcp);
        if (tracksConfiguration) beginToolConfiguration(t, 'marketplace');
        let configurationSucceeded = false;
        const oauthRequestId = t?.oauthMcp ? beginOAuthRequest(backendId) : null;
        setBusyId(backendId);
        if (t?.oauthMcp) {
          setAlert({ loading: true, visible: false, title: storeCopy.connectingTool(name), subtitle: storeCopy.writingMcpConfig, isInstall: true, isError: false, cancelable: false, toolId: backendId, requestId: oauthRequestId });
        } else if (hasConfig) {
          setAlert({ loading: true, visible: false, title: storeCopy.connectingTool(name), subtitle: storeCopy.validatingApiKey, isInstall: true, isError: false });
        } else if (hasPipDeps) {
          setAlert({ loading: true, visible: false, title: storeCopy.installingTool(name), subtitle: storeCopy.downloadingDeps, isInstall: true, isError: false });
        }
        try {
          const args = { toolId: backendId };
          if (userConfig && Object.keys(userConfig).length > 0) {
            args.config = userConfig;
          }
          const validationReport = await invokeTauri('install_marketplace_tool', args);
          if (t?.oauthMcp) {
            if (!isCurrentOAuthRequest(backendId, oauthRequestId)) return;
            setToolAuthStates(prev => ({
              ...prev,
              [backendId]: {
                installed: true,
                mcp_configured: true,
                oauth_required: true,
                oauth_token_present: false,
                status: 'auth_in_progress',
                message: storeCopy.waitingBrowserAuth,
              },
            }));
            const loginPromise = invokeTauri('start_marketplace_tool_oauth_login', { toolId: backendId, requestId: oauthRequestId })
              .catch(err => ({
                status: 'failed',
                message: String(err).slice(0, 240),
                server_name: oauthServerName,
              }));
            setAlert({
              loading: true,
              visible: false,
              title: storeCopy.connectingTool(name),
              subtitle: storeCopy.browserOpenedWaiting,
              isInstall: true,
              isError: false,
              cancelable: true,
              toolId: backendId,
              requestId: oauthRequestId,
            });
            const loginResult = await withUiTimeout(
              loginPromise,
              OAUTH_UI_TIMEOUT_MS,
              { ...oauthUiTimeoutResult(oauthServerName), message: storeCopy.oauthBrowserTimeout }
            );
            if (!isCurrentOAuthRequest(backendId, oauthRequestId)) return;
            if (loginResult?.status === 'timeout') {
              await invokeTauri('cancel_marketplace_tool_oauth_login', { toolId: backendId, requestId: oauthRequestId })
                .catch(err => console.error('cancel marketplace oauth after UI timeout failed:', err));
            }
            if (!isCurrentOAuthRequest(backendId, oauthRequestId)) return;
            const authStatus = await invokeTauri('get_marketplace_tool_auth_status', { toolId: backendId })
              .catch((err) => {
                console.error('get_marketplace_tool_auth_status after oauth failed:', err);
                return null;
              });
            if (!isCurrentOAuthRequest(backendId, oauthRequestId)) return;
            await loadBackendState();
            if (!isCurrentOAuthRequest(backendId, oauthRequestId)) return;

            const outcome = resolveOAuthInstallOutcome(name, loginResult, authStatus, storeCopy.oauthOutcome);
            if (!outcome.connected) {
              setToolAuthStates(prev => ({ ...prev, [backendId]: outcome.authState }));
              setAlert(outcome.alert);
              if (selectedTool && selectedTool.backendId === backendId) {
                setSelectedTool(prev => ({ ...prev, ...outcome.selectedToolPatch }));
              }
              return;
            }

            setToolAuthStates(prev => ({ ...prev, [backendId]: outcome.authState }));
            setAlert({ ...outcome.alert, toolId: backendId });
            if (selectedTool && selectedTool.backendId === backendId) {
              setSelectedTool(prev => ({ ...prev, ...outcome.selectedToolPatch }));
            }
            notifyComposerToolsChanged();
            configurationSucceeded = true;
            return;
          }
          await loadBackendState();
          // The command's Ok value IS the remote validation's discovered tool
          // inventory: report it on the success card so the validation outcome
          // reaches the user (round-2 review P2 — the report previously had no
          // production reader). Absent or empty (the tool declares no
          // validation) keeps the title-only card.
          const discoveredTools = Array.isArray(validationReport) ? validationReport : [];
          // 清单完全受远端控制：名字数截到 MAX_REPORTED_TOOLS、余量以计数收尾，
          // 单名再截到 MAX_REPORTED_TOOL_NAME_CHARS。React 转义防注入但不防布局
          // 灾难——恶意/失控远端可用海量或超长名字把卡片撑成巨幕，展示长度不能
          // 信任远端（review follow-up）。
          const reportedTools = discoveredTools
            .slice(0, MAX_REPORTED_TOOLS)
            .map(toolName => (
              toolName.length > MAX_REPORTED_TOOL_NAME_CHARS
                ? `${toolName.slice(0, MAX_REPORTED_TOOL_NAME_CHARS)}…`
                : toolName
            ));
          const overflowCount = discoveredTools.length - reportedTools.length;
          setAlert({
            visible: true,
            loading: false,
            title: hasConfig ? storeCopy.connectedQuoted(name) : storeCopy.installedQuoted(name),
            subtitle:
              discoveredTools.length > 0
                ? storeCopy.validatedToolsDiscovered(
                    overflowCount > 0 ? [...reportedTools, `+${overflowCount}`] : reportedTools,
                  )
                : undefined,
            isInstall: true,
            isError: false,
            // 清单卡是唯一需要提示语与副标题并存的卡片：其余带副标题的成功卡
            // （钉钉/腾讯会议已连接的"默认开启"提示、IMA 已连接）语义与
            // installHint（"默认关闭"）相抵触或重复，经 showInstallHint 显式
            // 开启，避免靠 isInstall 推断误伤（review follow-up）。
            showInstallHint: true,
            toolId: backendId,
          });
          if (selectedTool && selectedTool.backendId === backendId) {
            setSelectedTool(prev => ({ ...prev, installed: true }));
          }
          notifyComposerToolsChanged();
          configurationSucceeded = true;
        } catch (e) {
          if (t?.oauthMcp && !isCurrentOAuthRequest(backendId, oauthRequestId)) return;
          console.error('install failed:', e);
          // A post-landing consent failure returns after the pack committed:
          // refresh so the card shows the real (installed) state instead of
          // staying stale until the next mount or pinvou:tools-changed.
          await loadBackendState();
          if (t?.oauthMcp && !isCurrentOAuthRequest(backendId, oauthRequestId)) return;
          setAlert({ visible: true, loading: false, title: detailCopy.actions.operationFailed, subtitle: String(e && e.message ? e.message : e).slice(0, 240), isInstall: false, isError: true });
        } finally {
          if (tracksConfiguration) finishToolConfiguration(backendId, configurationSucceeded);
          if (t?.oauthMcp) {
            if (isCurrentOAuthRequest(backendId, oauthRequestId)) {
              clearOAuthRequest(backendId, oauthRequestId);
              setBusyId(busy => releaseBusy(busy, backendId));
            }
          } else {
            setBusyId(busy => releaseBusy(busy, backendId));
          }
        }
      };

      // 技能安装/卸载(无 configFields,直接装/卸)
      const handleSkillAction = async (backendId, isInstalled) => {
        if (!canMutateToolStore || busyRef.current) return;
        const t = skillCards.find(x => x.backendId === backendId);
        const name = t ? t.title : backendId;
        setBusyId(backendId);
        try {
          const cmd = isInstalled ? 'uninstall_marketplace_skill' : 'install_marketplace_skill';
          await invokeTauri(cmd, { skillId: backendId });
          await loadBackendState();
          setAlert({ visible: true, loading: false, title: isInstalled ? (t && t.userUploaded ? storeCopy.movedToRecycleBinQuoted(name) : storeCopy.uninstalledQuoted(name)) : storeCopy.installedQuoted(name), isInstall: !isInstalled, isError: false });
          if (selectedTool && selectedTool.backendId === backendId) {
            setSelectedTool(prev => ({ ...prev, installed: !isInstalled }));
          }
          notifyComposerToolsChanged();
        } catch (e) {
          console.error('skill action failed:', e);
          setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(isInstalled ? uninstallErrorCopy(e, storeCopy) : String(e)), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, backendId));
        }
      };

      // 预置技能更新:先弹二次确认(覆盖式更新会丢本地修改),确认后调
      // update_marketplace_skill 复用原子覆盖管线;保留技能启用状态(后端不重置 scope)。
      const [updateConfirm, setUpdateConfirm] = useState(null); // { backendId, skillId, name }
      const handleSkillUpdate = (backendId) => {
        if (!canMutateToolStore) return;
        // ima 连接器卡的更新落在其认领的 ima-skills 上(该技能不单独成卡)
        const skillId = backendId === 'ima' ? 'ima-skills' : backendId;
        const card = skillCards.find(x => x.backendId === backendId) || tools.find(x => x.backendId === backendId);
        setUpdateConfirm({ backendId, skillId, name: card ? card.title : skillId });
      };
      const doSkillUpdate = async () => {
        if (!updateConfirm || busyRef.current) return;
        const { backendId, skillId, name } = updateConfirm;
        setUpdateConfirm(null);
        setBusyId(backendId);
        try {
          await invokeTauri('update_marketplace_skill', { skillId });
          await loadBackendState();
          setAlert({ visible: true, loading: false, title: storeCopy.updatedQuoted(name), isInstall: true, isError: false });
          notifyComposerToolsChanged();
        } catch (e) {
          console.error('skill update failed:', e);
          setAlert({ visible: true, loading: false, title: storeCopy.operationFailedWith(String(e)), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, backendId));
        }
      };

      // 上传包展示名/说明编辑：后端动作下发 edit_display（actions.rs，source=Upload
      // 的已装包），点击弹编辑对话框；预填当前覆盖值（bundle 事实的 display_name/
      // display_description 原值），留空 = 清覆盖回退默认。保存调
      // update_bundle_display_meta 后按现有模式 loadBackendState 刷新。
      const [editDisplay, setEditDisplay] = useState(null); // { backendId, cardTitle, name, description }
      // eslint-disable-next-line react-hooks/refs -- pre-existing render-time ref mirror; the drop controller must see the dialog-open state synchronously, moving this to an effect would change gating timing (surfaced after connector-flow dedup)
      editDisplayRef.current = editDisplay; // 拖放 canAccept 经 ref 读最新弹窗态
      // 预填口径（与导入弹窗不同，是有意的）：编辑入口预填 extra 覆盖**原值**
      // （未设 = 空，留空保存即清覆盖回退默认）；导入入口预填**生效默认名**
      // （回退链取值），让用户直接保存固定默认或改名——见 doImportSkillZip。
      const handleEditDisplay = (backendId) => {
        if (!canMutateToolStore) return;
        const bf = (bundleStates[backendId] || {}).bundle || null;
        const card = skillCards.find(x => x.backendId === backendId) || tools.find(x => x.backendId === backendId);
        setEditDisplay({
          backendId,
          cardTitle: card ? card.title : backendId,
          name: (bf && bf.display_name) || '',
          description: (bf && bf.display_description) || '',
        });
      };
      // 返回值约定：成功 → null（调用方关弹窗）；失败 → 错误文案（弹窗保留
      // 输入内联展示，用户改完可直接重存，不必重新输入）。
      const doEditDisplaySave = async (values) => {
        const dlg = editDisplay;
        if (!dlg) return null;
        // 拖放导入进行中（busyId 槽位被 '__upload__' 占用）不得保存：busyId
        // 唯一，此处 setBusyId 会覆盖导入态、finally 提前放开拖放闸，成功后
        // 的 setEditDisplay(null) 还会误关导入刚自动弹出的预填对话框。返回
        // 错误文案让弹窗保留输入，导入完成后再保存。
        if (busyRef.current) return storeCopy.importingSkill;
        setBusyId(dlg.backendId);
        try {
          await invokeTauri('update_bundle_display_meta', {
            id: dlg.backendId,
            displayName: values.name,
            displayDescription: values.description,
          });
          setEditDisplay(null);
          await loadBackendState();
          // 展示名进了 list_marketplace_tools（composer 菜单数据源），
          // 与其它安装/卸载动作同款通知 composer 刷新，否则菜单滞留旧名。
          notifyComposerToolsChanged();
          // 详情弹窗持的是卡对象快照，loadBackendState 只刷新列表数据源；
          // 打开中的详情须单独补拉生效值（覆盖后的 name/description）。
          if (selectedTool && selectedTool.backendId === dlg.backendId) {
            try {
              const bs = await invokeTauri('bundle_readiness', { bundleId: dlg.backendId });
              const b = (bs && bs.bundle) || null;
              if (b) setSelectedTool(prev => (prev ? { ...prev, title: b.name || prev.title, desc: b.description == null ? prev.desc : b.description } : prev));
            } catch (err) {
              console.error('bundle_readiness refresh failed:', dlg.backendId, err);
            }
          }
          setAlert({ visible: true, loading: false, title: storeCopy.editDisplaySaved, isInstall: true, isError: false });
          return null;
        } catch (e) {
          console.error('update bundle display meta failed:', e);
          return String(e);
        } finally {
          setBusyId(busy => releaseBusy(busy, dlg.backendId));
        }
      };

      // 上传 zip 技能包:按钮走 Rust 原生 dialog,拖放走 base64 字节通道,
      // 成功/取消/失败/loading 处理统一在这里。导入命令返回新包 id（None/null=
      // 用户取消）；成功后立即打开展示信息编辑弹窗，名称预填当前生效默认名
      // （extra 覆盖 > 上传文件名/manifest 回退），用户可直接保存或改名，
      // 取消则不设覆盖、保留默认展示。
      const doImportSkillZip = async (invokeFn) => {
        if (!canMutateToolStore || busyRef.current) return;
        setBusyId('__upload__');
        setAlert({ loading: true, visible: false, title: storeCopy.importingSkill, subtitle: storeCopy.validatingSkillPackage, isInstall: true, isError: false });
        try {
          const newId = await invokeFn();
          if (newId) {
            await loadBackendState();
            setAlert({ visible: false, loading: false, title: '', isInstall: false, isError: false });
            // 预填默认名取后端生效值（bundle_readiness 已应用覆盖/回退口径）；
            // 拉取失败退化为 id 预填，弹窗照开。
            let bf = null;
            try {
              const bs = await invokeTauri('bundle_readiness', { bundleId: newId });
              bf = (bs && bs.bundle) || null;
            } catch (err) {
              console.error('bundle_readiness after import failed:', newId, err);
            }
            setEditDisplay({
              backendId: newId,
              cardTitle: (bf && bf.name) || newId,
              name: (bf && (bf.display_name || bf.name)) || newId,
              description: (bf && bf.display_description) || '',
            });
          } else {
            setAlert({ visible: false, loading: false, title: '', isInstall: false, isError: false }); // 用户取消
          }
        } catch (e) {
          console.error('import skill failed:', e);
          // Post-landing consent failures return after the pack committed:
          // refresh so the new card shows instead of staying stale until the
          // next mount or pinvou:tools-changed.
          loadBackendState();
          setAlert({ visible: true, loading: false, title: storeCopy.importFailedWith(String(e)), isInstall: false, isError: true });
        } finally {
          setBusyId(busy => releaseBusy(busy, '__upload__'));
        }
      };
      const handleUploadSkill = () => doImportSkillZip(() => invokeTauri('import_plugin_package_cmd'));
      const handleZipDrop = (files) => {
        const picked = pickSkillDrop(files);
        if (!picked) return Promise.resolve();
        const { file, kind } = picked;
        if (file.size > MAX_SKILL_ZIP_BYTES) {
          setAlert({ visible: true, loading: false, title: storeCopy.importFailedWith(storeCopy.zipTooLarge(MAX_SKILL_ZIP_BYTES / 1024 / 1024)), isInstall: false, isError: true });
          return Promise.resolve();
        }
        // 单 .md 技能文件走 import_skill_md_bytes；zip 插件包走统一导入字节通道。
        const command = kind === 'md' ? 'import_skill_md_bytes' : 'import_plugin_package_bytes_cmd';
        return doImportSkillZip(async () =>
          invokeTauri(command, { filename: file.name, dataBase64: await fileToBase64(file) }));
      };

      const connectIma = async (values = {}) => {
        if (!canMutateToolStore || busyRef.current) return;
        const clientId = (values.IMA_CLIENT_ID || '').trim();
        const apiKey = (values.IMA_API_KEY || '').trim();
        setBusyId('ima');
        setAlert({ loading: true, visible: false, title: detailCopy.actions.connectingIma, subtitle: detailCopy.actions.validatingIma, isInstall: true, isError: false });
        const tool = findLocalizedTool('ima');
        beginToolConfiguration(tool, 'marketplace');
        let succeeded = false;
        try {
          await invokeTauri('ima_connect', { clientId, apiKey });
          await loadBackendState();
          setAlert({ visible: true, loading: false, title: detailCopy.actions.connectedIma, subtitle: detailCopy.actions.imaEnabled, isInstall: true, isError: false, toolId: 'ima' });
          if (selectedTool && selectedTool.backendId === 'ima') {
            setSelectedTool(prev => ({ ...prev, installed: true }));
          }
          notifyComposerToolsChanged();
          succeeded = true;
        } catch (e) {
          reportConnectorFailure('ima', e, 'connect');
          // Round-25 minor 5 + round-30 m9 (review #455), merged with #615's
          // reportConnectorFailure routing. Since the deny-first consent gate
          // (PR #517) the connect flow registers consent BEFORE credentials or
          // skill content, so today no ima_connect error carries the consent
          // marker — a refused connect lands nothing and the generic
          // operationFailed copy is the honest state. The localized template
          // branch stays defensive: if a post-landing consent leg ever emits
          // the marker again, its "turn them off in the tools list" guidance
          // must surface through it instead of the generic copy. The matcher
          // keys on the backend marker pinned by
          // skill_gate::skill_gate_consent_failure_message_keeps_the_frontend_marker
          // and cross-compared against the Rust constant by
          // consent_marker_frontend.test.mjs.
          const msg = String(e && e.message ? e.message : e);
          const consentFailure = msg.includes(CONSENT_SYNC_FAILURE_MARKER);
          setAlert({
            visible: true, loading: false,
            title: detailCopy.actions.imaFailed,
            subtitle: consentFailure
              ? detailCopy.actions.imaSkillsFailed(
                detailCopy.showRawErrors ? msg.slice(0, 220) : detailCopy.actions.operationFailed,
              )
              : detailCopy.actions.operationFailed,
            isInstall: false, isError: true,
          });
        } finally {
          finishToolConfiguration('ima', succeeded);
          setBusyId(busy => releaseBusy(busy, 'ima'));
        }
      };

      const disconnectIma = async () => {
        if (!canMutateToolStore || busyRef.current) return;
        setBusyId('ima');
        try {
          await invokeTauri('ima_logout');
          await loadBackendState();
          setAlert({ visible: true, loading: false, title: detailCopy.actions.disconnectedIma, isInstall: false, isError: false });
          if (selectedTool && selectedTool.backendId === 'ima') {
            setSelectedTool(prev => ({ ...prev, installed: false }));
          }
          notifyComposerToolsChanged();
        } catch (e) {
          console.error('ima logout failed:', e);
          // 与上方 ima connect 的 catch 同一口径：原始错误详情只在
          // showRawErrors 开启时展示（en/ja 文案表声明 false），否则回落
          // operationFailed 通用文案。
          setAlert({
            visible: true, loading: false,
            title: detailCopy.actions.operationFailed,
            subtitle: detailCopy.showRawErrors
              ? String(e && e.message ? e.message : e).slice(0, 240)
              : detailCopy.actions.operationFailed,
            isInstall: false, isError: true,
          });
        } finally {
          setBusyId(busy => releaseBusy(busy, 'ima'));
        }
      };

      // Connector flow handlers: factory products + component closure injection (mirroring the original
      // connect*/disconnect*/*ResetFlow*/*Retry quartets; event-driven, busyId cleared in event/error branches).
      const flowDeps = { setBusyId, busyRef, storeCopy, detailCopy, loadBackendState, setAlert, beginToolConfiguration, finishToolConfiguration, findLocalizedTool };
      const connectConnector = (key) => CONNECTOR_FLOW_APIS[key].connect(flowDeps);
      const retryConnector = (key) => { connectConnector(key); };
      const disconnectConnector = (key) => CONNECTOR_FLOW_APIS[key].disconnect(flowDeps);
      const resetConnectorFlow = (key) => CONNECTOR_FLOW_APIS[key].resetFlow(flowDeps);
      // Fallback toast when "Open in browser" fails (e.g. the external-url allowlist rejects it); previously this failed silently.
      const browserOpenFailed = () => setAlert({ visible: true, loading: false, title: storeCopy.openBrowserFailed, isInstall: false, isError: true });

      // 安装/卸载入口
      const handleAction = async (backendId, isInstalled) => {
        if (!canMutateToolStore) return;
        // 有配套 MCP 的技能(公文=gongwen、PPT=pptx,manifest companion_skills 声明)：
        // - 安装 → 始终改走所属 MCP 安装（组合包语义：装 MCP 联动装 companion 技能）;
        // - 卸载 → MCP 已装走包级卸载（companion 随包联动删除）;MCP 未装但技能
        //   独立已装（历史遗留/单独安装）走技能级卸载（后端按实际物理位置删除,G3）;
        // 纯技能(无配套 MCP:如 visualizer、上传技能)才走 handleSkillAction。
        // 用 skillCards(含后端合成卡与 userUploaded 卡)而非静态 tsSkillsData 判定——
        // 静态卡已删除且上传技能不在静态表里,漏判会落到通用工具分支报「未知工具」。
        const companionMcpId = skillToMcp[backendId];
        if (companionMcpId) {
          const mcpBs = bundleStates[companionMcpId];
          const mcpInstalled = mcpBs ? mcpBs.installed : !!toolStates[companionMcpId];
          if (isInstalled && !mcpInstalled) return handleSkillAction(backendId, isInstalled);
          backendId = companionMcpId;
        }
        else if (skillCards.some(s => s.backendId === backendId) && tsToolsData.every(t => t.backendId !== backendId)) return handleSkillAction(backendId, isInstalled);
        const requestedTool = findLocalizedTool(backendId);
        if (!externalAuthAvailable && isRestrictedExternalAuthTool(requestedTool)) return;
        // feishu/wecom/dingtalk/tmeet use the CLI connection flow, not marketplace install:
        // not connected → open the detail dialog (progress card inside) + start connecting (feishu runs config init
        // --new: browser creates the app + two-stage QR scan, no form; two-stage/single-stage QR and single-stage
        // OAuth orchestration differ per connector listener). Routing-table order mirrors the original if-chain order.
        const cliFlowTool = CLI_FLOW_TOOLS[backendId];
        if (cliFlowTool) {
          if (busyRef.current) return;
          if (isInstalled) return disconnectConnector(backendId);
          const ct = tools.find(x => x[cliFlowTool.cliKey]) || localizeTool(tsToolsData.find(x => x.backendId === backendId), t);
          if (ct) setSelectedTool(ct);
          return connectConnector(backendId);
        }
        // IMA 是 OpenAPI Skill 连接器:校验凭据 + 安装 skill,不写 mcp.json。
        if (backendId === 'ima') {
          if (isInstalled) return disconnectIma();
          const it = tools.find(x => x.backendId === 'ima') || localizeTool(tsToolsData.find(x => x.backendId === 'ima'), t);
          if (!it) return;
          beginToolConfiguration(it, 'marketplace');
          setConfigDialog({
            backendId,
            name: it.title,
            fields: it.configFields || [],
            configTitle: it.configTitle,
            configDescription: it.configDescription,
            configDocUrl: it.configDocUrl,
            configDocLabel: it.configDocLabel,
          });
          return;
        }
        const tool = findLocalizedTool(backendId);
        // 组合包化的本地能力(pptx)只有 companion 技能卡、无连接器卡,名称回退到技能卡
        const name = tool ? tool.title : ((skillCards.find(x => x.backendId === backendId) || {}).title || backendId);

        // 安装：有 configFields 的工具先弹配置弹窗
        if (!isInstalled) {
          // Obsidian：连接前先探测本机状态——没装/没库就引导，不默默装个用不了的连接器
          if (backendId === 'obsidian') {
            let st = null;
            try { st = await invokeTauri('detect_obsidian'); } catch { /* no-op by design; see surrounding context */ }
            if (st && st.state && st.state !== 'ok') { setObsidianGuide({ backendId, name, ...st }); return; }
            return doInstall(backendId, {});
          }
          if (tool?.configFields && tool.configFields.length > 0) {
            beginToolConfiguration(tool, 'marketplace');
            setConfigDialog({
              backendId,
              name,
              fields: tool.configFields,
              configTitle: tool.configTitle,
              configDescription: tool.configDescription,
              configDocUrl: tool.configDocUrl,
              configDocLabel: tool.configDocLabel,
            });
            return;
          }
          return doInstall(backendId, {});
        }

        // 卸载
        if (busyRef.current) return;
        setBusyId(backendId);
        try {
          await invokeTauri('uninstall_marketplace_tool', { toolId: backendId });
          await loadBackendState();
          if (tool?.oauthMcp) {
            setToolAuthStates(prev => ({
              ...prev,
              [backendId]: {
                installed: false,
                mcp_configured: false,
                oauth_required: true,
                oauth_token_present: false,
                status: 'not_installed',
                message: storeCopy.notConnectedYet(name),
              },
            }));
          }
          // 上传插件卸载后进回收站（预置插件直接卸载），提示文案据此区分。
          setAlert({ visible: true, loading: false, title: tool && tool.userUploaded ? storeCopy.movedToRecycleBinQuoted(name) : storeCopy.uninstalledQuoted(name), isInstall: false, isError: false });
          if (selectedTool && selectedTool.backendId === backendId) {
            setSelectedTool(prev => ({ ...prev, installed: false, authStatus: 'not_installed', authMessage: '' }));
          }
          notifyComposerToolsChanged();
        } catch (e) {
          console.error('uninstall failed:', e);
          // Surface the refusal detail (companion-teardown abort, recycle
          // preflight, scope-lock refusal) — the sibling install path does;
          // a bare title hides actionable guidance.
          setAlert({ visible: true, loading: false, title: detailCopy.actions.operationFailed, subtitle: uninstallErrorCopy(e, storeCopy), isInstall: false, isError: true });
        } finally {
          // 收尾只释放自己的槽位,防误清异步期间接手的别的操作(同 releaseBusy)。
          setBusyId(busy => releaseBusy(busy, backendId));
        }
      };

      useEffect(() => {
        if (selectedTool) document.body.style.overflow = 'hidden';
        else document.body.style.overflow = 'unset';
        return () => { document.body.style.overflow = 'unset'; };
      }, [selectedTool]);

      // 详情弹窗的动作按钮必须吃实时状态：弹窗持有的是点开时的卡对象快照，
      // 连接/断开/更新完成后 loadBackendState 只刷新列表数据源（bundleStates 等），
      // 快照停留旧值——按钮滞留「连接」，而横幅按实时连接态已显示「已连接」，
      // 要重开弹窗才恢复（用户实机报告）。按钮驱动且会随操作流变化的字段从列表
      // 实时卡覆盖（与列表卡同源同值）：installed/actions，以及 updateAvailable
      // ——ima/组合卡的「更新」入口由它注入（后端 actions 不含 update），不覆盖则
      // 弹窗内更新成功后「更新」幻影滞留，再点会对同版本重复走覆盖式更新。其余
      // 展示字段维持快照（生效名/说明的显式补拉见 doEditDisplaySave）。查找要求
      // backendId 非空：即将上线占位卡没有 backendId，按 undefined 匹配会撞上
      // 第一张占位卡（今日各占位卡按钮字段恒等、渲染无差，仍不应依赖该巧合）。
      // 卡已不在列表（卸载后消失的自定义包/上传技能/随包解散的组合卡）时回退
      // 快照，渲染与修复前逐字节一致——卸载路径会 patch 快照 installed
      // （handleAction/handleSkillAction），旧分支据其渲染；OAuth selectedToolPatch
      // 与卸载 patch 在实时卡命中的主路径同样承重（authStatus 驱动「重新授权」
      // 文案），并非仅供回退的死代码，勿当冗余清理。
      const selectedLiveTool = selectedTool && selectedTool.backendId
        ? (tools.find(x => x.backendId === selectedTool.backendId)
          || skillCards.find(x => x.backendId === selectedTool.backendId))
        : null;
      const detailTool = selectedTool
        ? (selectedLiveTool
          ? { ...selectedTool, installed: selectedLiveTool.installed, actions: selectedLiveTool.actions, updateAvailable: selectedLiveTool.updateAvailable }
          : selectedTool)
        : null;
      // Detail page "Connected" banner (five connectors, one shared visual shell): CLI connectors need the connection
      // state ready and the flow card collapsed; ima has no flow card, connection state only. Mutually exclusive, at most one shows.
      // Detail page "Connected" banner (five connectors, one shared visual shell): CLI connectors need the connection
      // state ready and the flow card collapsed; ima has no flow card, connection state only. Mutually exclusive, at most one shows.
      // Round-6 review: after a consent-persist or skill-enable failure the connection IS up but the
      // connector is NOT enabled (fail-closed revoke) — the enabled-by-default banner copy would
      // claim the opposite once the error card is dismissed, so a latched failure falls back to the
      // title-only connected copy until the next connect reaches done.
      const consentSyncFailedByTool = { feishu: feishuConsentSyncFailed, wecom: wecomConsentSyncFailed, dingtalk: dingtalkConsentSyncFailed, tmeet: tmeetConsentSyncFailed };
      const connectedBannerText = (key) => (consentSyncFailedByTool[key]
        ? storeCopy.connectedTool(storeCopy.toolNames[key])
        : storeCopy.connectedBanner(storeCopy.toolNames[key]));
      const connectedBanners = [
        { show: !!selectedTool?.feishuCli && feishuConnected && !feishuFlow, text: connectedBannerText('feishu') },
        { show: !!selectedTool?.wecomCli && wecomConnected && !wecomFlow, text: connectedBannerText('wecom') },
        { show: !!selectedTool?.dingtalkCli && dingtalkConnected && !dingtalkFlow, text: connectedBannerText('dingtalk') },
        { show: !!selectedTool?.tmeetCli && tmeetConnected && !tmeetFlow, text: connectedBannerText('tmeet') },
        { show: !!selectedTool?.imaOpenapi && imaConnected, text: storeCopy.connectedBannerIma },
      ];

      return (
        <div ref={storeRootRef} className="flex-1 flex flex-col w-full h-full relative z-10 overflow-hidden antialiased selection:bg-blue-200 dark:selection:bg-blue-900">
          {createPortal(<TsAlert alert={localizeConnectorAlert(alert, storeCopy, detailCopy)} theme={theme} copy={storeCopy} onDismiss={() => setAlert(a => ({ ...a, visible: false }))} onCancelLoading={cancelOAuthLoading} onNewChat={() => { const tid = alert.toolId; setAlert(a => ({ ...a, visible: false })); if (onNewChat) onNewChat(tid); }} />, document.body)}
          {/* 拖放技能包 overlay:可接受拖放期间全屏提示(pointer-events-none 不挡点击) */}
          {dropActive && canMutateToolStore && (
            <div data-testid="tool-store-drop-overlay" className="fixed inset-0 z-[80] flex items-center justify-center pointer-events-none bg-blue-500/10">
              <div className="rounded-3xl border-2 border-dashed border-blue-500 bg-white/90 dark:bg-[#1C1C1E]/90 px-8 py-6 text-center shadow-2xl">
                <Upload size={28} className="mx-auto mb-3 text-blue-500" />
                <p className="text-[15px] font-semibold">{storeCopy.dropSkillZipHere}</p>
              </div>
            </div>
          )}
          {createPortal(<TsConfigDialog
            // 配置对象在不同工具之间复用同一弹窗组件；用工具 id 作为 key，
            // 关闭或切换工具时重建本地字段状态，避免把上一工具的 Key 带入安装请求。
            key={(externalAuthAvailable && configDialog?.backendId) || 'closed'}
            config={externalAuthAvailable ? configDialog : null}
            copy={storeCopy}
            onOpenError={browserOpenFailed}
            onCancel={() => { if (configDialog?.backendId) { finishToolConfiguration(configDialog.backendId, false); } setConfigDialog(null); }}
            onConfirm={(values) => { const bid = configDialog?.backendId; setConfigDialog(null); if (bid === 'ima') connectIma(values); else doInstall(bid, values); }}
          />, document.body)}
          {createPortal(<TsObsidianGuide
            guide={obsidianGuide}
            copy={storeCopy}
            allowDownload={can('localModelSetup')}
            onCancel={() => setObsidianGuide(null)}
            onDownload={() => invokeTauri('open_external_url', { url: 'https://obsidian.md/' }).catch(() => {})}
            onRetry={async () => {
              let st = null;
              try { st = await invokeTauri('detect_obsidian'); } catch { /* silent: treat not-installed as a probe failure */ }
              if (st && st.state === 'ok') { const bid = obsidianGuide?.backendId; setObsidianGuide(null); doInstall(bid, {}); }
              else setObsidianGuide(g => g ? { ...g, ...st } : g);
            }}
          />, document.body)}
          {/* 预置技能更新二次确认:覆盖为商店最新版本,本地修改会丢失(WebView2 下
              window.confirm 不弹;ConfirmDialog 自带 portal,Esc/IME 守卫与
              backdrop 关闭由 ModalShell 统一承载;原 SheetRowConfirm 挂在
              z-[200] 的 ModalBackdrop 上,层级显式保持 z-[200],#817 B1) */}
          {updateConfirm && (
            <ConfirmDialog
              zIndexClass="z-[200]"
              title={storeCopy.updateSkillTitle(updateConfirm.name)}
              description={storeCopy.updateSkillOverwriteHint}
              cancelLabel={storeCopy.cancel}
              confirmLabel={(t.uiToolCommon || {}).update}
              onConfirm={doSkillUpdate}
              onCancel={() => setUpdateConfirm(null)}
            />
          )}
          {/* 飞书扫码二维码已内联进 FeishuFlowCard（详情弹窗内），不再单独浮层 */}
          {/* 企微扫码弹窗由流程态派生（无独立 state）：factory 的 wecom:qr 监听把
              qr/qrUrl 写进跨视图流程卡，phase==='qr' 时弹出；取消/成功/失败都会让
              流程离开 qr 相位，弹窗随之关闭。 */}
          {wecomFlow && wecomFlow.phase === 'qr' && (() => {
            // Factory resetFlow：backend cancel is silent (no wecom:error cleanup),
            // so the cancel must clear the flow itself, otherwise the detail/mini
            // flow cards stay stale on "waiting for scan".
            const cancel = () => resetConnectorFlow('wecom');
            return createPortal((
            // biome-ignore lint/a11y/noStaticElementInteractions: backdrop click-to-close layer; the keyboard path is covered by the dialog's own close/cancel control
            // biome-ignore lint/a11y/useKeyWithClickEvents: backdrop click-to-close layer; the keyboard path is covered by the dialog's cancel control
            <div className="fixed inset-0 z-[200] flex items-center justify-center p-4" style={{ backgroundColor: 'rgba(0,0,0,0.5)', WebkitBackdropFilter: 'blur(8px)', backdropFilter: 'blur(8px)' }} onClick={cancel}>
              {/* biome-ignore lint/a11y/noStaticElementInteractions: click-bubbling stop layer so backdrop close only fires outside the panel */}
{/* biome-ignore lint/a11y/useKeyWithClickEvents: click-bubbling stop layer; keyboard events need no bubbling */}
              <div className="bg-white dark:bg-[#1C1C1E] rounded-3xl p-7 w-full max-w-[440px] flex flex-col items-center text-center shadow-2xl" onClick={e => e.stopPropagation()}>
                <h3 className="text-[19px] font-bold text-slate-900 dark:text-white mb-4">{storeCopy.connectTitle(storeCopy.toolNames.wecom)}</h3>
                {/* Real auth QR emitted by the backend (wecom-cli --output-qrcode PNG), one scan straight to authorization.
                    Previously an iframe embedded the /ai/qc/gen landing page: WKWebView often failed to render the code,
                    and encoding the landing-page URL as a QR made users scan a second time. */}
                {wecomFlow.qr && (
                  <img src={wecomFlow.qr} alt={storeCopy.wecomQrAlt} decoding="async" className="w-52 h-52 rounded-2xl border border-slate-200 bg-white p-1 dark:border-white/10" />
                )}
                <div className="mt-4 text-[13px] text-slate-500 dark:text-slate-400">{storeCopy.wecomScanHint}</div>
                <div className="flex items-center gap-1.5 mt-2 text-[13px] text-slate-500 dark:text-slate-400">
                  <span className="w-2 h-2 rounded-full bg-amber-400 animate-pulse"></span> {storeCopy.waitingAuth}
                </div>
                <button type="button" onClick={() => { if (wecomFlow.qrUrl) invokeTauri('open_external_url', { url: wecomFlow.qrUrl }).catch(browserOpenFailed); }} className="mt-4 text-[13px] text-blue-600 dark:text-blue-400 hover:underline">{storeCopy.openInBrowser}</button>
                <button type="button" onClick={cancel} className="mt-3 px-6 py-2 rounded-full text-[14px] font-semibold bg-slate-100 dark:bg-[#2C2C2E] text-slate-600 dark:text-slate-300">{storeCopy.cancel}</button>
              </div>
            </div>
            ), document.body);
          })()}
          {/* 上传包展示名/说明编辑弹窗（edit_display 动作触发；条件挂载，state 初值即当前覆盖值）。
              key 按 backendId 强制重挂载：编辑目标切换（重开/自动预填）时不得复用旧包的
              useState 输入初值、保存却写进新包 id（串台）。弹窗开着时的拖放导入已在
              canAccept 处拒绝（editDisplayRef），原位替换路径不再可达。 */}
          {editDisplay && createPortal(<TsEditDisplayDialog
            key={editDisplay.backendId}
            dialog={editDisplay}
            copy={storeCopy}
            onCancel={() => setEditDisplay(null)}
            onConfirm={doEditDisplaySave}
          />, document.body)}
          {/* 回收站彻底删除二次确认:物理删除包文件与回收站条目,不可恢复
              (ConfirmDialog destructive,层级保持原 ModalBackdrop 的 z-[200],
              #817 B1;testid 保持回收站 pin 不变) */}
          {purgeConfirm && (
            <ConfirmDialog
              zIndexClass="z-[200]"
              destructive
              title={storeCopy.recyclePurgeTitle(purgeConfirm.name)}
              description={storeCopy.recyclePurgeHint}
              cancelLabel={storeCopy.cancel}
              confirmLabel={storeCopy.recyclePurge}
              confirmTestId="recycled-purge-confirm"
              onConfirm={doPurgeRecycled}
              onCancel={() => setPurgeConfirm(null)}
            />
          )}
          {/* 回收站子页面:点入口后整个插件中心内容区切换为回收站页面(非弹窗),
              返回按钮回到主列表;彻底删除二次确认仍用弹窗(见上方 purgeConfirm) */}
          {showRecycleBin && (
          <div className="flex-1 flex flex-col bg-white dark:bg-[#131314] text-slate-900 dark:text-white transition-colors duration-300 font-sans overflow-y-auto custom-scrollbar p-4 sm:p-6 lg:p-10">

            <header className="z-30 bg-white/80 dark:bg-[#131314]/80 backdrop-blur-2xl transition-colors">
              <div className="max-w-[1400px] mx-auto border-b border-slate-200/50 pb-6 dark:border-white/10">
                <div className="flex items-center gap-3">
                  <button type="button" data-testid="recycle-bin-back" onClick={() => setShowRecycleBin(false)} title={storeCopy.back} aria-label={storeCopy.back}
                    className="w-9 h-9 rounded-full bg-slate-100 dark:bg-white/10 hover:bg-slate-200 dark:hover:bg-white/20 flex items-center justify-center text-slate-600 dark:text-slate-300 transition-colors shrink-0">
                    <ChevronLeft size={20} />
                  </button>
                  <h1 className="shrink-0 text-[26px] font-normal tracking-tight">{storeCopy.recycleBinTitle}</h1>
                </div>
              </div>
            </header>

            <main className="flex-1">
              <div className="max-w-[1400px] mx-auto pt-5 pb-8">
                {recycledPlugins.length > 0 ? (
                  <ul data-testid="recycled-plugin-list" className="flex flex-col">
                    {recycledPlugins.map((item) => {
                      const name = item.display_name || item.id;
                      // recycled_at 非法（旧数据/异常写入）时不渲染时间，避免透出 "Invalid Date"
                      const recycledDate = item.recycled_at ? new Date(item.recycled_at) : null;
                      const recycledAt = recycledDate && !Number.isNaN(recycledDate.getTime()) ? recycledDate.toLocaleString() : '';
                      return (
                        <li key={item.id} data-testid={`recycled-plugin-${item.id}`} className="flex items-center gap-4 py-3 border-b border-slate-100 dark:border-white/5 last:border-0">
                          <div className="flex-1 min-w-0">
                            <h3 className="text-[15px] font-semibold text-slate-900 dark:text-white truncate">{name}</h3>
                            <div className="flex items-center gap-2 mt-1">
                              <span className="text-[10px] font-semibold text-slate-400 dark:text-slate-500 bg-slate-100 dark:bg-slate-800 px-1.5 py-0.5 rounded uppercase tracking-wide">{(storeCopy.typeLabels || {})[item.kind] || item.kind}</span>
                              {recycledAt && <span className="text-[12px] text-slate-400 dark:text-slate-500">{storeCopy.recycledAt(recycledAt)}</span>}
                            </div>
                          </div>
                          {canMutateToolStore && (
                            <div className="flex items-center gap-2 shrink-0">
                              <button type="button" data-testid={`recycled-restore-${item.id}`} onClick={() => handleRestoreRecycled(item)}
                                disabled={!!item.package_missing || busyId === item.id}
                                title={item.package_missing ? storeCopy.recycleRestoreUnavailable : undefined}
                                className="inline-flex h-8 items-center rounded-full bg-blue-600 px-4 text-[12px] font-semibold text-white shadow-sm transition-colors hover:bg-blue-700 disabled:opacity-40 disabled:cursor-not-allowed">
                                {storeCopy.recycleRestore}
                              </button>
                              <button type="button" data-testid={`recycled-export-${item.id}`} onClick={() => handleExportRecycled(item)}
                                disabled={!!item.package_missing || busyId === item.id}
                                title={item.package_missing ? storeCopy.recycleExportUnavailable : undefined}
                                className="inline-flex h-8 items-center rounded-full bg-slate-100 px-4 text-[12px] font-semibold text-slate-700 shadow-sm transition-colors hover:bg-slate-200 disabled:opacity-40 disabled:cursor-not-allowed dark:bg-[#2C2C2E] dark:text-slate-200 dark:hover:bg-[#3A3A3C]">
                                {storeCopy.recycleExport}
                              </button>
                              <button type="button" data-testid={`recycled-purge-${item.id}`} onClick={() => setPurgeConfirm({ id: item.id, name })}
                                disabled={busyId === item.id}
                                className="inline-flex h-8 items-center rounded-full bg-slate-100 px-4 text-[12px] font-semibold text-rose-600 shadow-sm transition-colors hover:bg-slate-200 disabled:opacity-40 dark:bg-[#2C2C2E] dark:text-rose-400 dark:hover:bg-[#3A3A3C]">
                                {storeCopy.recyclePurge}
                              </button>
                            </div>
                          )}
                        </li>
                      );
                    })}
                  </ul>
                ) : (recycledLoading || !recycledLoaded) ? (
                  <EmptyState
                    testId="recycle-bin-loading"
                    className="py-24 flex flex-col items-center"
                    icon={<Spinner size={24} tone="brand" className="mb-4" />}
                    title={storeCopy.recycleBinLoading}
                    titleClassName="text-slate-500 dark:text-slate-400"
                  />
                ) : recycledLoadFailed ? (
                  <EmptyState
                    testId="recycle-bin-load-failed"
                    className="py-24 flex flex-col items-center"
                    icon={<Trash2 size={28} />}
                    iconClassName="w-16 h-16 mb-4 rounded-full bg-amber-50 dark:bg-amber-500/10 text-amber-500"
                    title={storeCopy.recycleBinLoadFailed}
                    titleClassName="text-slate-500 dark:text-slate-400"
                  />
                ) : (
                  <EmptyState
                    className="py-24 flex flex-col items-center"
                    icon={<Trash2 size={28} />}
                    iconClassName="w-16 h-16 mb-4 rounded-full bg-slate-100 dark:bg-slate-800 text-slate-400"
                    title={storeCopy.recycleBinEmpty}
                    titleClassName="text-xl font-semibold text-slate-800 dark:text-slate-200 mb-2"
                    hint={storeCopy.recycleBinEmptyHint}
                    hintClassName="text-slate-500 dark:text-slate-400"
                  />
                )}
              </div>
            </main>
          </div>
          )}
          {/* Builtin plugins subpage (docs/builtin-toolset-contract.md §3.1
              transparency/audit window): fully read-only; shows the tool list,
              security level, version (upgraded with the app) and data access
              scopes; no uninstall, no toggles. Same structure as the recycle-bin
              subpage: the back button returns to the main list. */}
          {showBuiltinPlugins && (
          <div className="flex-1 flex flex-col bg-white dark:bg-[#131314] text-slate-900 dark:text-white transition-colors duration-300 font-sans overflow-y-auto custom-scrollbar p-4 sm:p-6 lg:p-10">

            <header className="z-30 bg-white/80 dark:bg-[#131314]/80 backdrop-blur-2xl transition-colors">
              <div className="max-w-[1400px] mx-auto border-b border-slate-200/50 pb-6 dark:border-white/10">
                <div className="flex items-center gap-3">
                  <button type="button" data-testid="builtin-plugins-back" onClick={() => setShowBuiltinPlugins(false)} title={storeCopy.back} aria-label={storeCopy.back}
                    className="w-9 h-9 rounded-full bg-slate-100 dark:bg-white/10 hover:bg-slate-200 dark:hover:bg-white/20 flex items-center justify-center text-slate-600 dark:text-slate-300 transition-colors shrink-0">
                    <ChevronLeft size={20} />
                  </button>
                  <h1 className="shrink-0 text-[26px] font-normal tracking-tight">{(builtinCopy || {}).sectionTitle}</h1>
                </div>
                {(builtinCopy || {}).pageIntro && (
                  <p className="mt-3 text-[13px] text-slate-500 dark:text-slate-400 leading-relaxed">{builtinCopy.pageIntro}</p>
                )}
              </div>
            </header>

            <main className="flex-1">
              <div className="max-w-[1400px] mx-auto pt-5 pb-8">
                <ul data-testid="builtin-plugin-list" className="flex flex-col">
                  {builtinPluginCards.map((tool) => (
                    <li key={tool.id}>
                      <BuiltinPluginCard tool={tool} copy={builtinCopy} />
                    </li>
                  ))}
                </ul>
              </div>
            </main>
          </div>
          )}
          {!showRecycleBin && !showBuiltinPlugins && (
          <div className="flex-1 flex flex-col bg-white dark:bg-[#131314] text-slate-900 dark:text-white transition-colors duration-300 font-sans overflow-y-auto custom-scrollbar p-4 sm:p-6 lg:p-10">

            {/* Header */}
            <header className="z-30 bg-white/80 dark:bg-[#131314]/80 backdrop-blur-2xl transition-colors">
              <div className="max-w-[1400px] mx-auto border-b border-slate-200/50 pb-6 dark:border-white/10">
                <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between sm:gap-4">
                  <div className="flex items-center justify-between sm:block sm:shrink-0">
                    <h1 className="shrink-0 text-[26px] font-normal tracking-tight">{storeCopy.title}</h1>
                  </div>
                  <div className="flex min-w-0 flex-wrap items-center justify-end gap-3 sm:ml-8 sm:flex-1 sm:flex-nowrap">
                    <IosSearchField
                      compact
                      inputTestId="tool-store-search"
                      value={searchQuery}
                      onChange={(e) => setSearchQuery(e.target.value)}
                      placeholder={storeCopy.search}
                      clearLabel={t.clearSearch}
                      className="min-w-0 basis-full flex-1 sm:basis-auto sm:max-w-[520px]"
                    />
                    <div className="flex shrink-0 items-center justify-end gap-3">
                      <button type="button" data-testid="tool-store-guide" onClick={() => setShowGuide(true)} title={storeCopy.guide.title}
                        className="inline-flex h-9 items-center rounded-full bg-slate-100 px-4 text-[13px] font-semibold shadow-sm transition-colors hover:bg-slate-200 dark:bg-[#2C2C2E] dark:text-white dark:hover:bg-[#3A3A3C]">
                        <BookOpen size={14} className="mr-2 opacity-70" />
                        <span>{storeCopy.guide.title}</span>
                      </button>
                      {canMutateToolStore && (
                        <button type="button" data-testid="tool-store-manage-visibility" onClick={() => setManagingVisibility(v => !v)} title={storeCopy.modeVisibilityHint}
                          className={`inline-flex h-9 items-center rounded-full px-4 text-[13px] font-semibold shadow-sm transition-colors ${managingVisibility ? 'bg-blue-600 text-white hover:bg-blue-700' : 'bg-slate-100 text-slate-700 hover:bg-slate-200 dark:bg-[#2C2C2E] dark:text-white dark:hover:bg-[#3A3A3C]'}`}>
                          <Settings size={14} className="mr-2 opacity-70" />
                          <span>{managingVisibility ? storeCopy.doneManagingVisibility : storeCopy.manageVisibility}</span>
                        </button>
                      )}
                      {canMutateToolStore && (
                        <button type="button" data-testid="tool-store-upload-btn" onClick={handleUploadSkill} title={storeCopy.uploadSkillPackage} disabled={busyId === '__upload__'}
                          className="inline-flex h-9 items-center rounded-full bg-slate-100 px-4 text-[13px] font-semibold shadow-sm transition-colors hover:bg-slate-200 disabled:opacity-50 dark:bg-[#2C2C2E] dark:text-white dark:hover:bg-[#3A3A3C]">
                          <Upload size={14} className="mr-2 opacity-70" />
                          <span>{storeCopy.uploadSkillPackage}</span>
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              </div>
            </header>

            {/* Main scrollable area */}
            <main className="flex-1">
              <div className="max-w-[1400px] mx-auto pt-5 pb-8 flex gap-6 items-start">

                {/* 左侧二级分类快速导航（仅分区浏览态显示，点击跳转到对应分区） */}
                {navSections.length > 0 && (
                  <aside className="hidden lg:block w-40 shrink-0 sticky top-6">
                    <nav className="flex flex-col gap-1">
                      {navSections.map(s => (
                        <button type="button" key={s.id} onClick={() => scrollToSection(s.id)}
                          className="flex items-center justify-between gap-2 w-full px-3 py-2 rounded-xl text-left text-[13px] font-medium text-slate-600 hover:bg-slate-100 hover:text-slate-900 dark:text-slate-300 dark:hover:bg-white/5 dark:hover:text-white transition-colors">
                          <span className="truncate">{s.label}</span>
                          <span className="text-[11px] text-slate-400 dark:text-slate-500 tabular-nums shrink-0">{s.items.length}</span>
                        </button>
                      ))}
                    </nav>
                  </aside>
                )}

                {/* Category filter + tool list */}
                <section className="flex-1 min-w-0">
                  <div className={`flex flex-col gap-4 mb-6 pb-5 ${searching ? 'sm:flex-row sm:items-end justify-between' : ''}`}>
                    {searching && (
                      <div className="flex items-center gap-3">
                        <button type="button" onClick={() => setSearchQuery('')} title={storeCopy.back}
                          className="w-9 h-9 rounded-full bg-slate-100 dark:bg-white/10 hover:bg-slate-200 dark:hover:bg-white/20 flex items-center justify-center text-slate-600 dark:text-slate-300 transition-colors shrink-0">
                          <ChevronLeft size={20} />
                        </button>
                        <h2 className="text-[13px] font-bold uppercase tracking-wider text-[#3C3C43]/60 dark:text-[#EBEBF5]/60">
                          {storeCopy.results}
                        </h2>
                      </div>
                    )}
                    <div className="flex flex-col gap-3">
                        {/* 主维度切换:按类型 / 按业务,决定二级筛选集合;下方列表始终按另一维度分区 */}
                        <div className="flex h-9 shrink-0 items-center self-start rounded-full bg-slate-100 p-1 shadow-sm dark:bg-[#2C2C2E]">
                          {[{ key: 'type', label: storeCopy.groupByType }, { key: 'business', label: storeCopy.groupByBusiness }].map(seg => (
                            <button type="button" key={seg.key} onClick={() => { setGroupBy(seg.key); setActiveCategory('all'); }}
                              className={`inline-flex h-7 items-center rounded-full px-3 text-[13px] font-semibold transition-colors whitespace-nowrap ${
                                groupBy === seg.key
                                  ? 'bg-white text-slate-900 shadow-sm dark:bg-[#3A3A3C] dark:text-white'
                                  : 'text-slate-700 hover:bg-slate-200 dark:text-white dark:hover:bg-[#3A3A3C]'
                              }`}>
                              {seg.label}
                            </button>
                          ))}
                        </div>
                        <div className="flex gap-2 overflow-x-auto no-scrollbar scroll-smooth">
                          {groupChips.map((chip) => {
                            const isActive = activeCategory === chip.id;
                            return (
                              <button type="button"
                                key={chip.id}
                                onClick={() => { setActiveCategory(chip.id); }}
                                className={`h-9 whitespace-nowrap shrink-0 text-[13px] px-3.5 rounded-full font-semibold transition-colors ${isActive
                                  ? 'bg-[#3A3A3C] text-[#fff] dark:bg-[#fff] dark:text-[#000]'
                                  : 'bg-[#F2F2F7] text-[#000] dark:bg-[#2C2C2E] dark:text-[#fff]'}`}
                              >
                                {chip.label}
                              </button>
                            );
                          })}
                          <button type="button" data-testid="tool-store-installed-only" onClick={() => setInstalledOnly(v => !v)} title={storeCopy.installedOnly}
                            className={`ml-auto h-9 whitespace-nowrap shrink-0 inline-flex items-center rounded-full px-3.5 text-[13px] font-semibold transition-colors ${installedOnly
                              ? 'bg-blue-600 text-[#fff] hover:bg-blue-700'
                              : 'bg-[#F2F2F7] text-[#000] dark:bg-[#2C2C2E] dark:text-[#fff]'}`}>
                            <Check size={14} className="mr-1.5 opacity-70" />
                            <span>{storeCopy.installedOnly}</span>
                          </button>
                          <button type="button" data-testid="tool-store-recycle-bin" onClick={() => setShowRecycleBin(true)} title={storeCopy.recycleBin}
                            className="h-9 whitespace-nowrap shrink-0 inline-flex items-center rounded-full px-3.5 text-[13px] font-semibold transition-colors bg-[#F2F2F7] text-[#000] hover:bg-slate-200 dark:bg-[#2C2C2E] dark:text-[#fff] dark:hover:bg-[#3A3A3C]">
                            <Trash2 size={14} className="mr-1.5 opacity-70" />
                            <span>{storeCopy.recycleBin}</span>
                          </button>
                          {/* Builtin plugins entry (docs/builtin-toolset-contract.md §3.1):
                              a dedicated read-only subpage, kept out of the regular card flow */}
                          {builtinPluginCards.length > 0 && (
                            <button type="button" data-testid="tool-store-builtin-plugins" onClick={() => setShowBuiltinPlugins(true)} title={(builtinCopy || {}).sectionTitle}
                              className="h-9 whitespace-nowrap shrink-0 inline-flex items-center rounded-full px-3.5 text-[13px] font-semibold transition-colors bg-[#F2F2F7] text-[#000] hover:bg-slate-200 dark:bg-[#2C2C2E] dark:text-[#fff] dark:hover:bg-[#3A3A3C]">
                              <Package size={14} className="mr-1.5 opacity-70" />
                              <span>{(builtinCopy || {}).sectionTitle}</span>
                            </button>
                          )}
                          <span className="hidden xl:flex min-w-0 items-center gap-1.5 text-[12px] text-slate-400 dark:text-slate-500 pl-1">
                            <span className="truncate">{storeCopy.guide.dragHintShort}</span>
                            <button type="button" onClick={() => setShowGuide(true)} aria-label={storeCopy.guide.title} title={storeCopy.guide.title}
                              className="shrink-0 w-[18px] h-[18px] rounded-full bg-slate-200 dark:bg-white/10 text-slate-500 dark:text-slate-400 hover:bg-slate-300 dark:hover:bg-white/20 flex items-center justify-center text-[11px] font-bold leading-none">?</button>
                          </span>
                        </div>
                      </div>
                  </div>

                  {filteredTools.length > 0 ? (
                    <div key="tool-store-list-grid" className={sectioned ? 'pb-7 space-y-8' : 'grid grid-cols-1 lg:grid-cols-2 gap-4 pb-7'}>
                      {(sectioned ? listSections : [{ id: 'flat', label: null, items: filteredTools }]).map((section) => (
                        <div key={`section-${section.id}`} id={sectioned ? `store-section-${section.id}` : undefined} className="scroll-mt-24">
                          {section.label && (
                            <div className="flex items-baseline gap-2 mb-2 px-3">
                              <h3 className="text-[13px] font-bold uppercase tracking-wider text-[#3C3C43]/60 dark:text-[#EBEBF5]/60">{section.label}</h3>
                              <span className="text-[12px] font-semibold text-slate-400 dark:text-slate-500 tabular-nums">{section.items.length}</span>
                            </div>
                          )}
                          <div className={sectioned ? 'grid grid-cols-1 lg:grid-cols-2 gap-4' : 'contents'}>
                            {section.items.map((tool) => (
                              // biome-ignore lint/a11y/useKeyWithClickEvents: row click is a shortcut; the keyboard path is covered by the row's real buttons
                              // biome-ignore lint/a11y/noStaticElementInteractions: row click hot zone, not a standalone interactive control
                              <div
                                key={`list-${tool.id}`}
                                onClick={() => openToolDetail(tool)}
                                className="group flex items-center gap-4 py-3 cursor-pointer px-3 border-b border-slate-100 dark:border-white/5 last:border-0"
                              >
                                <TsToolIcon tool={tool} className="h-16 w-16 flex-shrink-0 rounded-[16px] border border-black/5 shadow-sm transition-shadow group-hover:shadow dark:border-white/5" imageClassName="h-11 w-11" fallbackSize={30} />
                                <div className="flex-1 min-w-0 flex flex-col justify-center py-1">
                                  <h3 className="text-[17px] font-semibold text-slate-900 dark:text-white truncate tracking-tight">{tool.title}</h3>
                                  <p className="text-[13px] text-slate-500 dark:text-slate-400 truncate mt-0.5 font-medium">{tool.subtitle}</p>
                                  <div className="flex items-center gap-2 mt-1.5">
                                    <span className="text-[10px] font-semibold text-slate-400 dark:text-slate-500 bg-slate-100 dark:bg-slate-800 px-1.5 py-0.5 rounded uppercase tracking-wide">{(storeCopy.catalogTypes || {})[tool.type] || tool.type}</span>
                                    {tool.internal ? (
                                      <span className="text-[10px] font-semibold text-sky-700 dark:text-sky-300 bg-sky-100 dark:bg-sky-500/15 px-1.5 py-0.5 rounded-full">{storeCopy.internalDirect}</span>
                                    ) : tool.authRequired && (
                                      <span className="text-[10px] text-amber-500/80 dark:text-amber-400/80 flex items-center gap-0.5">
                                        <Zap size={10} /> {storeCopy.keyRequired}
                                      </span>
                                    )}
                                  </div>
                                </div>
                                <div className="flex flex-col items-center justify-center gap-1.5 pl-2">
                                  {(() => {
                                    const cf = tool.feishuCli ? feishuFlow : tool.wecomCli ? wecomFlow : tool.dingtalkCli ? dingtalkFlow : tool.tmeetCli ? tmeetFlow : null;
                                    if (externalAuthAvailable && cf && (cf.phase === 'running' || cf.phase === 'qr')) {
                                      return <FeishuMini flow={cf} onClick={() => openToolDetail(tool)} copy={storeCopy.mini} />;
                                    }
                                    // 管理可见性编辑态：卡片出现每个模式的勾选框，勾选 = 可见。
                                    if (managingVisibility) {
                                      return (
                                        // biome-ignore lint/a11y/useKeyWithClickEvents: click-propagation stop layer; the keyboard path is covered by the checkbox itself
                                        // biome-ignore lint/a11y/noStaticElementInteractions: click-propagation stop layer, non-interactive container
                                        <div className="flex flex-col items-start gap-1" onClick={(e) => e.stopPropagation()}>
                                          {[{ key: 'plain', label: storeCopy.modePlain }, { key: 'code', label: storeCopy.modeCode }].map((m) => {
                                            // Placeholder cards (no backendId) and builtin skill cards (the
                                            // builtin flag, e.g. visual-design) take no part in visibility
                                            // configuration: their checkboxes stay disabled. backendId alone is
                                            // not enough — round-5 M3 gave the builtin skill a backendId, and
                                            // its hide write carries no MCP catalog id, passes the backend
                                            // guard, and would silently drop the builtin skill from that
                                            // mode's composer/model while the composer's builtin row ignores
                                            // `hidden` and keeps presenting it as always-on (UI/model
                                            // divergence, §3.1 gap — round-6 M2). A failed visibility read
                                            // (visibilityLoaded=false) disables the checkboxes too: the
                                            // handler exits early, but a clickable checkbox with no feedback
                                            // misleads the user into thinking the change took effect
                                            // (review round 4).
                                            const checkDisabled = !tool.backendId || tool.builtin || !visibilityLoaded;
                                            // 读回比对与写入同口径：后端 hidden 集按包 id 返回，companion 卡先经
                                            // skillToMcp 映射为所属包 id；同时回退比对原始技能 id，兼容历史版本
                                            // 按独立技能 id 落库的条目（未装→装边界）（五轮评审）。
                                            const visPkgId = skillToMcp[tool.backendId] || tool.backendId;
                                            const hiddenSet = hiddenByMode[m.key] || new Set();
                                            const visible = !hiddenSet.has(visPkgId) && !hiddenSet.has(tool.backendId);
                                            return (
                                              <label key={m.key} className={`flex items-center gap-2 ${checkDisabled ? 'opacity-40 cursor-not-allowed' : 'cursor-pointer'}`}>
                                                <input
                                                  type="checkbox"
                                                  checked={visible}
                                                  disabled={checkDisabled}
                                                  onChange={() => toggleModeVisibility(tool.backendId, m.key, !visible)}
                                                  className="h-4 w-4 rounded border-slate-300 accent-blue-600"
                                                />
                                                <span className={`text-[12px] font-medium ${visible ? 'text-slate-700 dark:text-slate-200' : 'text-slate-400 dark:text-slate-500'}`}>{m.label}</span>
                                              </label>
                                            );
                                          })}
                                        </div>
                                      );
                                    }
                                    return <PlatformToolAction tool={tool} busy={busyId === tool.backendId} onAction={handleAction} onUpdate={handleSkillUpdate} onEditDisplay={handleEditDisplay} onExport={handleExportInstalled} copy={storeCopy} t={t} />;
                                  })()}
                                </div>
                              </div>
                            ))}
                          </div>
                        </div>
                      ))}
                    </div>
                  ) : (
                    <EmptyState
                      className="py-24 flex flex-col items-center"
                      icon={<Server size={28} />}
                      iconClassName="w-16 h-16 mb-4 rounded-full bg-slate-100 dark:bg-slate-800 text-slate-400"
                      title={searching ? storeCopy.emptyNoMatch : (installedOnly ? storeCopy.emptyNoInstalled : storeCopy.emptyNoTools)}
                      titleClassName="text-xl font-semibold text-slate-800 dark:text-slate-200 mb-2"
                      hint={searching ? storeCopy.emptyNoMatchHint : (installedOnly ? (canMutateToolStore ? storeCopy.emptyNoInstalledHint : storeCopy.emptyNoInstalledHintReadonly) : storeCopy.emptyNoToolsHint)}
                      hintClassName="text-slate-500 dark:text-slate-400"
                      action={!searching && !installedOnly && canMutateToolStore && (
                        <button type="button" data-testid="tool-store-empty-upload-btn" onClick={handleUploadSkill}
                          className="mt-5 inline-flex h-9 items-center rounded-full bg-blue-600 px-5 text-[13px] font-semibold text-white shadow-sm transition-colors hover:bg-blue-700">
                          <Upload size={14} className="mr-2" />{storeCopy.uploadSkillPackage}
                        </button>
                      )}
                    />
                  )}
                </section>

              </div>
            </main>
          </div>
          )}

          {/* 插件指南弹窗：拖入安装说明 + 插件包介绍 + 规范文档下载 */}
          {showGuide && createPortal((
            // biome-ignore lint/a11y/noStaticElementInteractions: backdrop click-to-close layer; the keyboard path is covered by the dialog's own close/cancel control
            // biome-ignore lint/a11y/useKeyWithClickEvents: backdrop click-to-close layer; the keyboard path is covered by the dialog header close button
            <div
              className="fixed inset-0 z-[90] flex items-center justify-center p-4 sm:p-6 bg-slate-900/40 dark:bg-black/60 backdrop-blur-md transition-all duration-300"
              onClick={() => setShowGuide(false)}
            >
              {/* biome-ignore lint/a11y/noStaticElementInteractions: click-bubbling stop layer so backdrop close only fires outside the panel */}
{/* biome-ignore lint/a11y/useKeyWithClickEvents: click-bubbling stop layer; keyboard events need no bubbling */}
              <div
                className="relative w-full max-w-2xl bg-white dark:bg-[#1C1C1E] rounded-[28px] shadow-2xl overflow-hidden flex flex-col max-h-[90vh] border border-slate-200/50 dark:border-white/10"
                onClick={(e) => e.stopPropagation()}
              >
                <div className="flex items-center justify-between px-6 py-4 border-b border-slate-200/50 dark:border-white/10">
                  <h2 className="text-[18px] font-semibold">{storeCopy.guide.title}</h2>
                  <button type="button" onClick={() => setShowGuide(false)} aria-label={storeCopy.guide.close}
                    className="w-8 h-8 rounded-full hover:bg-slate-100 dark:hover:bg-white/10 flex items-center justify-center text-slate-500 dark:text-slate-400">
                    <XIcon size={16} />
                  </button>
                </div>
                <div className="px-6 py-5 overflow-y-auto custom-scrollbar space-y-5">
                  <section>
                    <h3 className="text-[14px] font-semibold mb-1.5">{storeCopy.guide.dragTitle}</h3>
                    <p className="text-[13px] text-slate-600 dark:text-slate-300 leading-relaxed">{storeCopy.guide.dragDesc}</p>
                    <h4 className="text-[12px] font-semibold text-slate-400 dark:text-slate-500 mt-3 mb-1.5 uppercase tracking-wide">{storeCopy.guide.typesTitle}</h4>
                    <ul className="flex flex-wrap gap-1.5">
                      {storeCopy.guide.types.map(t => (
                        <li key={t} className="text-[12px] px-2.5 py-1 rounded-full bg-slate-100 dark:bg-white/10 text-slate-700 dark:text-slate-200">{t}</li>
                      ))}
                    </ul>
                    <p className="mt-2.5 text-[12px] text-blue-600 dark:text-blue-400 leading-relaxed">{storeCopy.guide.formatsNote}</p>
                  </section>
                  <section>
                    <h3 className="text-[14px] font-semibold mb-1.5">{storeCopy.guide.introTitle}</h3>
                    <p className="text-[13px] text-slate-600 dark:text-slate-300 leading-relaxed">{storeCopy.guide.introDesc}</p>
                  </section>
                  <section>
                    <h3 className="text-[14px] font-semibold mb-1.5">{storeCopy.guide.specTitle}</h3>
                    <p className="text-[13px] text-slate-600 dark:text-slate-300 leading-relaxed">{storeCopy.guide.specDesc}</p>
                    <button type="button" onClick={downloadSpec} data-testid="tool-store-download-spec"
                      className="mt-3 inline-flex h-9 items-center rounded-full bg-blue-600 px-4 text-[13px] font-semibold text-white shadow-sm transition-colors hover:bg-blue-700">
                      <Download size={14} className="mr-2" />{storeCopy.guide.downloadSpec}
                    </button>
                    <p className="mt-2 text-[11px] text-slate-400 dark:text-slate-500">{storeCopy.guide.downloadHint}</p>
                  </section>
                </div>
              </div>
            </div>
          ), document.body)}

          {/* Detail modal — portal 到 body：否则被主内容区 backdrop-blur 祖先造的包含块困住，
              fixed inset-0 只盖住右侧内容区、盖不到左侧栏。portal 后蒙层铺满整个视口。 */}
          {selectedTool && createPortal((
            // biome-ignore lint/a11y/noStaticElementInteractions: backdrop click-to-close layer; the keyboard path is covered by the dialog's own close/cancel control
            // biome-ignore lint/a11y/useKeyWithClickEvents: backdrop click-to-close layer; the keyboard path is covered by the dialog header close button
            <div
              className="fixed inset-0 z-[90] flex items-center justify-center p-4 sm:p-6 bg-slate-900/40 dark:bg-black/60 backdrop-blur-md transition-all duration-300"
              onClick={() => setSelectedTool(null)}
            >
              {/* biome-ignore lint/a11y/noStaticElementInteractions: click-bubbling stop layer so backdrop close only fires outside the panel */}
{/* biome-ignore lint/a11y/useKeyWithClickEvents: click-bubbling stop layer; keyboard events need no bubbling */}
              <div
                className="ts-modal-in relative w-full max-w-2xl bg-white dark:bg-[#1C1C1E] rounded-[32px] shadow-2xl overflow-hidden flex flex-col max-h-[90vh] border border-slate-200/50 dark:border-white/10"
                onClick={(e) => e.stopPropagation()}
              >
                <div className="absolute top-0 right-0 w-full px-6 py-5 flex items-center justify-end z-20 pointer-events-none">
                  <button type="button"
                    onClick={() => setSelectedTool(null)}
                    className="pointer-events-auto w-8 h-8 flex items-center justify-center rounded-full bg-slate-100/80 dark:bg-black/50 backdrop-blur text-slate-500 dark:text-slate-300 hover:bg-slate-200 dark:hover:bg-black transition-colors"
                  >
                    <XIcon size={18} />
                  </button>
                </div>

                <div className="overflow-y-auto p-6 sm:p-10 no-scrollbar pt-12">
                  <div className="flex flex-col sm:flex-row items-start gap-6 sm:gap-8 mb-8">
                    <TsToolIcon tool={selectedTool} className="h-28 w-28 flex-shrink-0 rounded-[28px] border border-black/5 shadow-md sm:h-32 sm:w-32 sm:rounded-[32px] dark:border-white/5" imageClassName="h-20 w-20 sm:h-24 sm:w-24" fallbackSize={56} />
                    <div className="flex-1">
                      <h2 className="text-2xl sm:text-3xl font-extrabold text-slate-900 dark:text-white mb-2 tracking-tight">{selectedTool.title}</h2>
                      <p className="text-[17px] text-slate-500 dark:text-slate-400 mb-5 font-medium">{selectedTool.subtitle}</p>
                      <div className="flex flex-col items-end gap-1.5">
                        <PlatformToolAction tool={detailTool} busy={busyId === selectedTool.backendId} onAction={handleAction} onUpdate={handleSkillUpdate} onEditDisplay={handleEditDisplay} onExport={handleExportInstalled} size="lg" copy={storeCopy} t={t} />
                        {((selectedTool.feishuCli && !feishuConnected) || (selectedTool.wecomCli && !wecomConnected) || (selectedTool.dingtalkCli && !dingtalkConnected) || (selectedTool.tmeetCli && !tmeetConnected)) && <span className="text-[11px] text-slate-500 dark:text-slate-400">{storeCopy.firstUseOnlineInstall}</span>}
                      </div>
                    </div>
                  </div>

                  <div className="flex items-center justify-between py-5 mb-8 border-y border-slate-100 dark:border-white/5 overflow-x-auto no-scrollbar gap-8">
                    <div className="flex flex-col flex-shrink-0">
                      <span className="text-[11px] text-slate-500 dark:text-slate-400 font-semibold uppercase tracking-wider mb-1">{storeCopy.detailInterfaceType}</span>
                      <span className="text-xl font-bold text-slate-800 dark:text-slate-200">{(storeCopy.catalogTypes || {})[selectedTool.type] || selectedTool.type}</span>
                      <span className="text-[12px] text-slate-500 dark:text-slate-400 mt-1 flex items-center gap-1"><Server size={12}/> {storeCopy.detailOfficialSupport}</span>
                    </div>
                    <div className="w-px h-12 bg-slate-200 dark:bg-slate-800 flex-shrink-0" />
                    <div className="flex flex-col flex-shrink-0">
                      <span className="text-[11px] text-slate-500 dark:text-slate-400 font-semibold uppercase tracking-wider mb-1">{storeCopy.detailVersion}</span>
                      <span className="text-xl font-bold text-slate-800 dark:text-slate-200">{selectedTool.version}</span>
                      <span className="text-[12px] text-slate-500 dark:text-slate-400 mt-1">{storeCopy.detailStableRelease}</span>
                    </div>
                    <div className="w-px h-12 bg-slate-200 dark:bg-slate-800 flex-shrink-0" />
                    <div className="flex flex-col flex-shrink-0 pr-4">
                      <span className="text-[11px] text-slate-500 dark:text-slate-400 font-semibold uppercase tracking-wider mb-1">{storeCopy.detailLatency}</span>
                      <span className="text-xl font-bold text-slate-800 dark:text-slate-200">{selectedTool.latency}</span>
                      <span className="text-[12px] text-slate-500 dark:text-slate-400 mt-1 flex items-center gap-1"><Globe size={12}/> {storeCopy.detailGlobalAccel}</span>
                    </div>
                  </div>

                  {externalAuthAvailable && selectedTool.feishuCli && feishuFlow && (
                    <FeishuFlowCard flow={feishuFlow} steps={storeCopy.feishuSteps} name={storeCopy.toolNames.feishu} copy={detailCopy.flow} errors={storeCopy.connectorErrors} onRetry={() => retryConnector('feishu')} onCancel={() => resetConnectorFlow('feishu')} onBrowserOpenError={browserOpenFailed} />
                  )}
                  {externalAuthAvailable && selectedTool.wecomCli && wecomFlow && (
                    <FeishuFlowCard flow={wecomFlow} steps={storeCopy.wecomSteps} name={storeCopy.toolNames.wecom} copy={detailCopy.flow} errors={storeCopy.connectorErrors} twoStep={false} onRetry={() => retryConnector('wecom')} onCancel={() => resetConnectorFlow('wecom')} onBrowserOpenError={browserOpenFailed} />
                  )}
                  {externalAuthAvailable && selectedTool.dingtalkCli && dingtalkFlow && (
                    <FeishuFlowCard flow={dingtalkFlow} steps={storeCopy.dingtalkSteps} name={storeCopy.toolNames.dingtalk} copy={detailCopy.flow} errors={storeCopy.connectorErrors} twoStep={false} onRetry={() => retryConnector('dingtalk')} onCancel={() => resetConnectorFlow('dingtalk')} onBrowserOpenError={browserOpenFailed} />
                  )}
                  {externalAuthAvailable && selectedTool.tmeetCli && tmeetFlow && (
                    <FeishuFlowCard flow={tmeetFlow} steps={detailCopy.tmeetSteps} name={detailCopy.tools.tmeet.title} copy={detailCopy.flow} errors={storeCopy.connectorErrors} twoStep={false} browserAuth={!!tmeetFlow.browserAuth} onRetry={() => retryConnector('tmeet')} onCancel={() => resetConnectorFlow('tmeet')} onBrowserOpenError={browserOpenFailed} />
                  )}
                  {connectedBanners.filter(b => b.show).map((banner, i) => (
                    <div key={`connected-banner-${i}`} className="mb-8 flex items-center gap-3 p-4 rounded-2xl bg-emerald-50 dark:bg-emerald-500/10 border border-emerald-200 dark:border-emerald-500/30">
                      <span className="w-8 h-8 rounded-lg bg-emerald-500 grid place-items-center text-white flex-shrink-0">✓</span>
                      <span className="text-emerald-700 dark:text-emerald-300 font-semibold text-[15px]">{banner.text}</span>
                    </div>
                  ))}

                  {selectedTool.internal && (
                    <div className="mb-8 rounded-2xl border border-indigo-200/70 bg-indigo-50/70 p-4 dark:border-indigo-400/20 dark:bg-indigo-500/10">
                      <p className="text-[14px] leading-relaxed text-slate-700 dark:text-slate-200">{storeCopy.internalDetailDesc}</p>
                      <p className="mt-2 text-[12px] leading-relaxed text-indigo-700 dark:text-indigo-300">{storeCopy.internalUsageHint}</p>
                    </div>
                  )}

                  <div>
                    <h3 className="text-[19px] font-bold text-slate-900 dark:text-white mb-4">{storeCopy.aboutTitle}</h3>
                    <div className="text-slate-600 dark:text-slate-300 leading-relaxed text-[15px] space-y-4 font-medium">
                      <p>{selectedTool.desc}</p>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          ), document.body)}
        </div>
      );
    };

export { ToolStoreView };
/* eslint-enable sonarjs/cognitive-complexity -- tool store main view;legacy view */
