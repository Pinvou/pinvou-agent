// 设置页「ACP 管理」（模型设置页内子页，原「Provider 管理」分节）：三 Agent 标签页
// + Provider 卡片（切换/编辑/删除）、导入导出、env 冲突警告、CLI 状态区（安装/更新/卸载）。

import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle, Download, Edit2, Lock, Plus, RefreshCw,
  Terminal, Trash2, Upload, X,
} from '../../components/icons.jsx';
import { invokeTauri, isTauriAvailable, tauriEvents } from '../../platform/tauri/client.js';
import { ModalShell } from '../../components/ModalShell.jsx';
import { useIntervalWhen } from '../../hooks/useIntervalWhen.js';
import {
  markAcpModelsProbePending,
  reseedDraftControlsAfterProviderSwitch,
} from '../codex/acp-draft-controls.js';
import { ProviderFormModal } from './ProviderFormModal.jsx';
import { StatusChip } from './StatusChip.jsx';
import { providerNoticeDurationMs } from './provider-notice-logic.js';

const AGENTS = [
  { key: 'codex' },
  { key: 'claude' },
  { key: 'kimi' },
];

function WireBadge({ wireApi, agent, copy }) {
  // codex 的记录归一为 openai 但写入器固定 responses，徽标如实显示 Responses；
  // kimi 原生协议显示 Kimi 原生（此前都会误标成 Anthropic 兼容）。
  const label = agent === 'codex'
    ? copy.wireResponses
    : wireApi === 'kimi'
      ? copy.wireKimi
      : wireApi === 'openai'
        ? copy.wireOpenai
        : copy.wireAnthropic;
  const openaiFamily = agent === 'codex' || wireApi === 'openai';
  return (
    <span className={`shrink-0 rounded-md px-1.5 py-0.5 text-[10px] font-semibold ${openaiFamily ? 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400' : 'bg-violet-500/10 text-violet-600 dark:text-violet-400'}`}>
      {label}
    </span>
  );
}

function KeyDot({ hasCredential, copy }) {
  return (
    <span className={`inline-flex items-center gap-1 text-[11px] ${hasCredential ? 'text-emerald-600 dark:text-emerald-400' : 'text-amber-600 dark:text-amber-400'}`}>
      <Lock size={12} />
      {hasCredential ? copy.keyOk : copy.keyNone}
    </span>
  );
}

// Confirm card dialog (backdrop click closes + right-aligned pill button footer). Two
// isomorphic sites: provider delete / CLI uninstall; the uninstall "also clean up config" checkbox comes in via
// children. The confirm callback keeps the caller's semantics: remove/uninstall setXxx(null) before awaiting
// (confirm closes the dialog, failure lands in the red error area); this component knows nothing of close timing.
// Built on the shared ModalShell (portal + focus restore + Escape): Esc now closes too, matching
// the backdrop/cancel paths; dismissal stays available while a confirm is disabled.
function CardConfirm({ title, desc, children, confirmLabel, cancelLabel, confirmTestId, confirmDisabled, onConfirm, onCancel, width }) {
  return (
    <ModalShell
      zIndexClass="z-[110]"
      backdropClass="absolute inset-0 cursor-default bg-black/45 backdrop-blur-[14px] animate-in fade-in duration-200"
      backdropLabel={cancelLabel}
      panelClass={`${width} rounded-[24px] p-6 bg-white text-[#1F1F1F] dark:bg-[#1E1F20] dark:text-[#E8EAED]`}
      onCancel={onCancel}
      title={
        <>
          <h3 className="text-[16px] font-semibold">{title}</h3>
          <p className="mt-2 text-[13px] leading-relaxed opacity-75">{desc}</p>
        </>
      }
      footer={
        <div className="mt-6 flex justify-end gap-2">
          <button type="button" onClick={onCancel} className="h-9 px-4 rounded-full text-[13px] font-semibold border border-black/[0.08] dark:border-white/[0.12]">{cancelLabel}</button>
          <button type="button" data-testid={confirmTestId} onClick={onConfirm} disabled={confirmDisabled} className="h-9 px-4 rounded-full bg-red-500 text-white text-[13px] font-semibold disabled:opacity-50">{confirmLabel}</button>
        </div>
      }
    >
      {children || null}
    </ModalShell>
  );
}

// Shared backdrop + card shell for the provider export/import dialogs (identical
// z-[110] blurred backdrop and w-[min(560px,...)] rounded-[24px] p-6 card; only the
// content and close handler differ). Children render verbatim inside the card so the
// pinned testids (acp-provider-export-json etc.) and DOM order survive: the export
// "select all" button resolves the textarea via closest('div').previousElementSibling,
// which requires the footer to directly follow the textarea. Built on the shared
// ModalShell (portal + focus restore + Escape to close).
function TransferModalShell({ onClose, children }) {
  return (
    <ModalShell
      zIndexClass="z-[110]"
      backdropClass="absolute inset-0 cursor-default bg-black/45 backdrop-blur-[14px] animate-in fade-in duration-200"
      panelClass="w-[min(560px,calc(100vw-24px))] rounded-[24px] p-6 bg-white text-[#1F1F1F] dark:bg-[#1E1F20] dark:text-[#E8EAED]"
      onCancel={onClose}
    >
      {children}
    </ModalShell>
  );
}

// 模块级缓存：设置页关闭导致组件卸载后仍存活，重开时同步水合（无加载闪烁），
// 随后后台静默刷新。键 = agent id；仅在本次 app 运行期内有效。
const PROVIDER_SECTION_CACHE = new Map();

// Per-agent install progress cache (round-44 review item 1): the command
// event fires only once when an install starts, so reopening Settings after
// unmounting could not recover the command or latest output line without a
// module-level cache. Keyed per agent so consuming one agent's parked outcome
// can never write its phase into another agent's completed log. Updated
// synchronously per agent (never cleared wholesale by an effect) so off-tab
// or post-unmount completions cannot clobber another agent's record.
const INSTALL_LOG_CACHE = new Map(); // agent -> { phase, log }
function writeInstallCache(agent, updater) {
  const current = INSTALL_LOG_CACHE.get(agent) || { phase: null, log: null };
  INSTALL_LOG_CACHE.set(agent, updater(current));
}

// Delete-result parking queue (round-16 review P2-4, extended by round-32
// review P2-2): the delete command may return only after the user has already
// left this settings section, and a one-shot notice lives solely in component
// state — once unmounted there is nowhere to put it and it cannot be restored
// when the section reopens. Results queue per initiating agent (a single
// pending slot let agent B's result overwrite agent A's undelivered one when
// both deletes reported a warning) and the currently mounted consumer is
// notified directly, so a remount between initiation and completion still
// receives the parked result. Agent A's result is never shown on other
// agents' tabs (same direction as loadAgent's selection guard).
const PENDING_DELETE_WARNINGS = new Map(); // initiating agent -> string[] (FIFO)
// The mounted instance registers a notifier here and clears it on unmount: a
// result arriving after a remount — when the initiating instance is already
// gone and no mount/tab-switch effect will re-run while the user stays put —
// still reaches the live consumer through it.
let PENDING_DELETE_WARNING_CONSUMER = null;
// Terminal install outcomes that finished while the initiating tab was NOT
// selected and before any progress event arrived (round-38 review item 3):
// the initiating instance's guarded completion skipped the phase/error
// writes, and the cross-mount heal cannot converge a run with no log and no
// installing phase — returning to the initiating tab used to restore a stuck
// "checking" card with no error. Parked per initiating agent; the restore
// effect consumes the entry when that tab is selected again. A new install
// run for the same agent drops its parked predecessor.
const PENDING_INSTALL_OUTCOMES = new Map(); // initiating agent -> { phase, error }

function keyringCleanupWarningText(warning, copy) {
  if (!warning || !warning.count) return '';
  const details = String(warning.details || '');
  if (typeof copy.keyringCleanupWarning === 'function') {
    return copy.keyringCleanupWarning(warning.count, details);
  }
  return String(copy.keyringCleanupWarning || '')
    .replace('{count}', () => String(warning.count))
    .replace('{details}', () => details);
}

/* eslint-disable sonarjs/cognitive-complexity -- composite view of three Agent tabs plus the install/import-export/delete flows;legacy view; tracked separately */
export function ProvidersSection({ t }) {
  const copy = t.uiAcpProviders;
  const [activeAgent, setActiveAgent] = useState('codex');
  const [view, setView] = useState(() => (PROVIDER_SECTION_CACHE.get('codex') || {}).view || null);
  const [status, setStatus] = useState(() => (PROVIDER_SECTION_CACHE.get('codex') || {}).status || null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const statusCleanupWarning = keyringCleanupWarningText(status?.keyring_cleanup_warning, copy);
  const statusError = status?.error ? String(status.error) : '';
  const displayedError = [...new Set([error, statusError].filter(Boolean))].join('\n');
  const [formOpen, setFormOpen] = useState(false);
  const [editing, setEditing] = useState(null);
  const [deleteConfirm, setDeleteConfirm] = useState(null);
  const [uninstallConfirm, setUninstallConfirm] = useState(null);
  const [busy, setBusy] = useState('');
  // busy 按 Agent 隔离：busy 记录触发时的标签页（后端安装/升级本就按 Agent
  // 互斥），切换标签页后其他 Agent 的按钮不被全局 busy 堵住。busyAgent 在
  // clearBusy 时清空，busyOnAgent 是「当前标签页有操作进行中」的派生值。
  const [busyAgent, setBusyAgent] = useState(null);
  const runBusy = op => {
    setBusy(op);
    setBusyAgent(activeAgent);
  };
  const clearBusy = () => {
    setBusy('');
    setBusyAgent(null);
  };
  const busyOnAgent = busy !== '' && busyAgent === activeAgent;
  // Notices are keyed by the agent they belong to (round-44 review item 2):
  // a single slot let a background success replace the active tab's notice —
  // B's delete completion overwrote A's just-delivered keyring cleanup
  // warning, cancelled its timer, and B's notice was hidden on A, leaving no
  // warning anywhere. Each agent keeps its own message + kind + timer; a
  // tab switch swaps which entry renders instead of dropping anything.
  const [notices, setNotices] = useState(() => new Map()); // agent -> { message, kind }
  const currentNotice = notices.get(activeAgent) || null;
  const [exportOpen, setExportOpen] = useState(false);
  const [exportJson, setExportJson] = useState('');
  const [importOpen, setImportOpen] = useState(false);
  const [importJson, setImportJson] = useState('');
  const [loginWaiting, setLoginWaiting] = useState(false);
  const [loginCode, setLoginCode] = useState('');
  const loginPollRef = useRef(null);
  const noticeTimers = useRef(new Map()); // agent -> timer id (one timer per agent)
  // Set false on unmount: late delete results must not setState on an
  // unmounted component (mount guard for the P2-4 parked delivery).
  const sectionMountedRef = useRef(true);
  // CLI 区「重新检测」局部 busy：recheck=true 会强制后端重新 spawn --version
  // 探测（最长 15s），期间必须给按钮转圈反馈，否则看起来「按了没反应」。
  // recheckingAgent 按标签页隔离：按一个只转当前标签页的按钮（后端本就只
  // 重探测该 Agent，其他标签页不该显示「在检测」）。
  const [rechecking, setRechecking] = useState(false);
  const [recheckingAgent, setRecheckingAgent] = useState(null);
  const recheckingOnAgent = rechecking && recheckingAgent === activeAgent;
  // 安装进度展示：installLog = { agent, command, line }（实际命令行 + 输出最新
  // 一行，来自 acp:install-progress 事件）；installPhase = checking/installing/
  // done/failed/cancelled 阶段标签。结束态保留展示（不自动收起），下次安装
  // 或重开窗口从缓存恢复。
  // Per-agent install records: { phase, log } keyed by agent (round-44
  // review item 1). The visible phase/log derive from the ACTIVE agent's own
  // record, so a parked outcome consumed for one agent can never write its
  // phase into another agent's still-displayed log.
  const [installRecords, setInstallRecords] = useState(() => new Map(INSTALL_LOG_CACHE));
  const currentInstall = installRecords.get(activeAgent) || { phase: null, log: null };
  const installPhase = currentInstall.phase;
  const installLog = currentInstall.log;
  // The status this instance last fetched itself after mount, as
  // { agent, seq }: the cross-mount heal trusts only self-fetched data — a
  // status snapshot restored from the module cache may predate the current
  // install's start (carrying the previous install's outcome). seq is the
  // install-run sequence captured when the fetch was DISPATCHED (not when
  // it landed): a command event for the active agent bumps the sequence, so
  // a snapshot issued before an observed run — including one still in
  // flight when the event arrives — can never satisfy the heal's freshness
  // check, and the next dispatch after the event re-arms it.
  const fetchedStatusRef = useRef(null);
  const installRunSeqRef = useRef(0);
  // 安装中状态从 status 派生而非本地 busy：设置页关闭重开后仍能恢复进行中 UI。
  const installing = Boolean(status && status.installing);

  const stopLoginPoll = () => {
    if (loginPollRef.current) {
      window.clearInterval(loginPollRef.current);
      loginPollRef.current = null;
    }
  };

  const startLoginPoll = agent => {
    stopLoginPoll();
    loginPollRef.current = window.setInterval(async () => {
      try {
        const next = await invokeTauri('get_acp_agent_status', { agentId: agent, recheck: true });
        setStatus(next);
        if (!next || !next.login_in_progress || next.authenticated) {
          stopLoginPoll();
          setLoginWaiting(false);
          setLoginCode('');
          refresh(true);
        }
      } catch {
        stopLoginPoll();
        setLoginWaiting(false);
      }
    }, 1500);
  };

  const startLogin = async () => {
    runBusy('login:' + activeAgent);
    setError('');
    try {
      const next = await invokeTauri('login_acp_agent', { agentId: activeAgent });
      setStatus(next);
      if (next && next.login_in_progress) {
        setLoginWaiting(true);
        startLoginPoll(activeAgent);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      clearBusy();
    }
  };

  const submitLoginCode = async () => {
    runBusy('login:' + activeAgent);
    try {
      const next = await invokeTauri('submit_acp_agent_login_code', {
        agentId: activeAgent,
        code: loginCode.trim(),
      });
      setStatus(next);
      setLoginCode('');
    } catch (e) {
      setError(String(e));
    } finally {
      clearBusy();
    }
  };

  const doLogout = async () => {
    runBusy('logout:' + activeAgent);
    try {
      await invokeTauri('logout_acp_agent', { agent: activeAgent });
      notify(copy.loggedOut);
      await refresh(true);
    } catch (e) {
      setError(String(e));
    } finally {
      clearBusy();
    }
  };

  // One-shot toast. The notice is bound to the agent it belongs to
  // (round-38 review item 2): the render only shows it while that agent is
  // the selected tab. Callers that pinned the initiating agent before
  // awaiting pass it explicitly; everyone else defaults to the tab selected
  // at call time. Stabilized with useCallback so effects can list it in
  // their deps (round-38 review item 1 — the [activeAgent] catch-up effect
  // must name its dependency).
  const activeAgentRef = useRef(activeAgent);
  activeAgentRef.current = activeAgent; // eslint-disable-line react-hooks/refs -- synchronously mirror the latest activeAgent during render so async callbacks can tell "still the current tab"
  const notify = useCallback((message, kind = 'ok', agent = activeAgentRef.current) => {
    // Guard against late async completions after unmount (e.g. delete
    // finishing after the user left Settings) so no uncleaned timer is armed.
    if (!sectionMountedRef.current) return;
    setNotices(prev => {
      const next = new Map(prev);
      next.set(agent, { message, kind });
      return next;
    });
    const timers = noticeTimers.current;
    if (timers.has(agent)) window.clearTimeout(timers.get(agent));
    timers.set(
      agent,
      window.setTimeout(() => {
        timers.delete(agent);
        setNotices(prev => {
          if (!prev.has(agent)) return prev;
          const next = new Map(prev);
          next.delete(agent);
          return next;
        });
      }, providerNoticeDurationMs(kind)),
    );
  }, []);

  // recheck=true 强制后端忽略探测缓存重新检测 CLI：安装/卸载/切换后的状态
  // 必须反映真实环境（读缓存会出现「装上了却没有卸载按钮」）。
  // quiet=true 跳过 loading spinner（后台轮询/标签页切换用，页面不闪烁）。
  // 缓存抬到模块级（PROVIDER_SECTION_CACHE）：设置页关闭重开/切换标签页都
  // 先显示缓存、后台静默更新，不再闪加载态。
  // loadAgent 按 agent 加载并写缓存，仅当该 agent 仍是当前标签页时更新展示；
  // 进入页面即三路并行加载（见下方 effect），切标签页全部读缓存秒开。
  const loadAgent = useCallback(async (agent, recheck = false, quiet = false) => {
    if (!quiet && agent === activeAgentRef.current) setLoading(true);
    // Capture the install-run sequence at dispatch: a response for a fetch
    // issued before a run was observed must not re-establish freshness after
    // that run's command event invalidates it (the snapshot would carry the
    // previous run's outcome with installing=false).
    const seqAtDispatch = installRunSeqRef.current;
    try {
      const [nextView, nextStatus] = await Promise.all([
        invokeTauri('list_acp_providers', { agent }),
        invokeTauri('get_acp_agent_status', recheck
          ? { agentId: agent, recheck: true }
          : { agentId: agent }),
      ]);
      PROVIDER_SECTION_CACHE.set(agent, { view: nextView, status: nextStatus });
      if (agent === activeAgentRef.current) {
        setView(nextView);
        setStatus(nextStatus);
        fetchedStatusRef.current = { agent, seq: seqAtDispatch };
      }
    } catch (e) {
      if (agent === activeAgentRef.current) setError(String(e));
    } finally {
      if (!quiet && agent === activeAgentRef.current) setLoading(false);
    }
  }, []);
  const refresh = useCallback(
    (recheck = false, quiet = false) => loadAgent(activeAgentRef.current, recheck, quiet),
    [loadAgent],
  );

  // CLI 区「重新检测」：强制后端重探测并给按钮转圈反馈（recheck 探测最长 15s）。
  const recheck = async () => {
    setRechecking(true);
    setRecheckingAgent(activeAgent);
    try {
      await refresh(true);
    } finally {
      setRechecking(false);
      setRecheckingAgent(null);
    }
  };

  // One-shot delivery of the P2-4 parked results for the CURRENT tab: deliver
  // immediately while the component is still mounted and drain every entry
  // queued for this agent; multiple parked warnings join into one warn-styled
  // notice so a second result can never overwrite an undelivered first one.
  // Results parked for other agents stay queued and are delivered by the
  // mount/tab-switch effect below.
  const deliverPendingDeleteWarnings = useCallback(() => {
    if (!sectionMountedRef.current) return;
    const agent = activeAgentRef.current;
    const parked = PENDING_DELETE_WARNINGS.get(agent);
    if (!parked || parked.length === 0) return;
    PENDING_DELETE_WARNINGS.delete(agent);
    // The delivered warning is bound to the agent whose queue it came from
    // (round-38 review item 2): an unscoped toast used to linger on another
    // tab for the whole warn duration.
    notify(parked.join('\n'), 'warn', agent);
  }, [notify]);

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously hydrate from cache/clear on tab switch; instant open without flashing a loading state
    setError('');
    // 进入页面/切换标签页：三个 Agent 并行加载。当前标签页有缓存先展示，
    // 其余后台静默刷新；无缓存的标签页照常显示加载态。
    for (const agent of AGENTS) {
      const cached = PROVIDER_SECTION_CACHE.get(agent.key);
      const hasCache = Boolean(cached && (cached.view || cached.status));
      if (agent.key === activeAgent && hasCache) {
        setView(cached.view || null);
        setStatus(cached.status || null);
      }
      if (agent.key === activeAgent && !hasCache) {
        setView(null);
        setStatus(null);
      }
      loadAgent(agent.key, false, agent.key !== activeAgent);
    }
  }, [loadAgent, activeAgent]);

  // 标签页切换/卸载时停掉登录轮询，避免把状态写到别的 Agent 上
  useEffect(() => {
    return () => {
      stopLoginPoll();
      setLoginWaiting(false);
    };
  }, [activeAgent]);

  // Mounted-consumer registration (round-32 review P2-2): a delete result
  // arriving after this section remounts cannot rely on the mount or
  // tab-switch effect below — those already ran while the queue was still
  // empty and will not re-fire while the user stays on the initiating agent's
  // tab. The notifier reads the queue and the selection through refs, so the
  // registered closure stays valid for this instance's whole lifetime.
  useEffect(() => {
    PENDING_DELETE_WARNING_CONSUMER = () => deliverPendingDeleteWarnings();
    return () => {
      PENDING_DELETE_WARNING_CONSUMER = null;
    };
  }, [deliverPendingDeleteWarnings]);

  // P2-4 catch-up delivery: when the delete completes the component may
  // already be unmounted or parked on another tab, so the results survive
  // navigation in the module-level queue; when re-entering the settings
  // section or switching back to the initiating agent's tab, deliver the
  // still-parked results here (one-shot, cleared on display). Deliver only
  // while the initiating agent is selected — A's delete result never renders
  // onto B's page.
  useEffect(() => {
    deliverPendingDeleteWarnings();
  }, [activeAgent, deliverPendingDeleteWarnings]);

  // Poll every 2s while installing. The installing flag comes from the
  // backend install lifecycle (entry through recorded outcome), independent
  // of CLI probes — read from cache (no recheck) + quiet (no loading flash)
  // to avoid re-running a --version probe every 2s and jittering the page.
  // Local busy also arms the poller: between issuing the install command and
  // the backend registering the install there is probe latency; polling
  // picks up status.installing (the cancel button appears with it).
  // An install observed through command events (started at another entrance
  // while this panel was mounted) may hold a stale status.installing=false,
  // so the installing phase itself — scoped to the agent whose card is
  // showing — arms the poller too, until the heal observes that run's own
  // terminal and the phase leaves installing.
  const installInFlight = installing
    || busy === 'install:' + activeAgent
    || (installPhase === 'installing' && installLog && installLog.agent === activeAgent);
  // 安装中 2s 轮询:#817 B3 起走共享的 useIntervalWhen(ref 经 latest-ref 同步,
  // refresh 身份变化不再重建定时器,轮询节奏保持)。
  useIntervalWhen(() => {
    refresh(false, true);
  }, 2000, installInFlight);

  // Per-agent install record writer (round-44 review item 1): stores phase,
  // outcome, and log together inside the initiating agent's own entry and
  // updates INSTALL_LOG_CACHE synchronously for that agent alone (never
  // clearing or touching unrelated tabs) so reopening Settings preserves the
  // command/output lines. Stabilized with useCallback so the event
  // subscription effect registers once without tearing down on re-renders.
  const applyInstallRecord = useCallback((agent, updater) => {
    setInstallRecords(prev => {
      const nextRecord = updater(prev.get(agent) || { phase: null, log: null });
      INSTALL_LOG_CACHE.set(agent, nextRecord);
      const next = new Map(prev);
      next.set(agent, nextRecord);
      return next;
    });
  }, []);
  const applyInstallLog = useCallback((agent, patch) => {
    applyInstallRecord(agent, record => ({
      ...record,
      log: { ...record.log, ...patch },
    }));
  }, [applyInstallRecord]);

  // 安装进度事件：后端逐行推送（kind=command 为实际执行的命令行，stdout/stderr
  // 为输出最新一行，80ms 限流）。只消费当前标签页 Agent 的事件，避免切页串扰。
  useEffect(() => {
    if (!isTauriAvailable()) return;
    let disposed = false;
    let unlisten = null;
    tauriEvents
      .listen('acp:install-progress', event => {
        const payload = event.payload || {};
        if (payload.agent !== activeAgentRef.current) return;
        if (payload.kind === 'command') {
          // A command event means a new install run started — possibly from
          // another entrance while this panel was mounted. Invalidate status
          // freshness captured before it: the heal must not consume the
          // previous run's outcome (a pre-run snapshot shows installing=false
          // with that outcome), and the next dispatch after this event
          // re-arms freshness for the new run.
          installRunSeqRef.current += 1;
          applyInstallRecord(payload.agent, record => ({ ...record, phase: 'installing' }));
          applyInstallLog(payload.agent, { agent: payload.agent, command: payload.value });
        } else if (payload.value) {
          applyInstallLog(payload.agent, { agent: payload.agent, line: payload.value });
        }
      })
      .then(fn => {
        // Registration is async: if it resolves after unmount, unregister
        // immediately or the listener leaks.
        if (disposed) { fn(); return; }
        unlisten = fn;
      });
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [applyInstallLog, applyInstallRecord]);

  // Restore the active agent's install card on mount or tab switch (per-agent
  // records, round-44 review item 1 — switching tabs never writes one agent's
  // terminal phase into another agent's log):
  // 1) Consume a parked outcome for the active agent first (round-38 item 3 +
  //    round-44): handles both pre-progress failures (no log) and post-command
  //    completions that settled while another tab was selected or unmounted.
  // 2) If the active agent's own record is already installing with its log,
  //    keep it until progress events or the cross-mount heal converge it.
  // 3) Otherwise, if backend status reports an in-progress install with a
  //    command (e.g. after an app restart) and this agent does not already
  //    hold a settled terminal phase, restore installing for this agent.
  useEffect(() => {
    const parkedOutcome = PENDING_INSTALL_OUTCOMES.get(activeAgent);
    if (parkedOutcome) {
      PENDING_INSTALL_OUTCOMES.delete(activeAgent);
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously restore the parked outcome into this agent's own record when its tab is selected again
      applyInstallRecord(activeAgent, current => ({ ...current, phase: parkedOutcome.phase }));
      if (parkedOutcome.error) {
        setError(parkedOutcome.error);
      }
      return;
    }
    const record = installRecords.get(activeAgent);
    if (record && record.phase === 'installing' && record.log) {
      return;
    }
    if (
      status &&
      status.installing &&
      status.install_command &&
      (!record || !record.phase || record.phase === 'checking')
    ) {
      applyInstallRecord(activeAgent, current => ({
        phase: 'installing',
        log: {
          ...current.log,
          agent: activeAgent,
          command: status.install_command,
          line: status.install_latest_line || (current.log && current.log.line),
        },
      }));
    }
  }, [status, activeAgent, installRecords, applyInstallRecord]);

  // Cross-mount install heal: while an install runs, this component can be
  // unmounted (settings panel closed / settings section switched), and
  // install_acp_agent's terminal state is delivered only to the unmounted
  // initiator — the "downloading" phase restored from the module cache would
  // never converge. The backend records the real outcome into
  // status.install_finished when install_acp_agent wraps up (cleared when the
  // next install starts), and this instance converges the stalled in-progress
  // phase from it. Guards map one-to-one to mis-convergence surfaces: busy
  // match = the initiating instance still converges via its own await, not
  // here; the log must exist and belong to the active agent (the checking
  // phase has no log and is not converged here — the phase is switched by the
  // command event); only a status this instance fetched itself, for this
  // agent, dispatched after the last observed run start is trusted —
  // freshness records the install-run sequence captured at dispatch, and a
  // command event bumps it, so a snapshot from before the current install
  // (which may carry the previous run's outcome with installing=false)
  // cannot close the heal; the status must belong to the active agent and
  // the backend must no longer be installing. The backend guarantees
  // installing covers the whole lifecycle up to the recorded outcome, so
  // "!status.installing with an outcome" means this run has wrapped up.
  useEffect(() => {
    if (installPhase !== 'installing') return;
    if (busy === 'install:' + activeAgent) return;
    if (!installLog || installLog.agent !== activeAgent) return;
    const fresh = fetchedStatusRef.current;
    if (!fresh || fresh.agent !== activeAgent || fresh.seq !== installRunSeqRef.current) return;
    if (!status || status.agent_id !== activeAgent || status.installing) return;
    const outcome = status.install_finished;
    if (!outcome) return;
    // Aligned with the initiating instance's catch branch: on failure
    // (non-cancelled) echo the error cause recorded in this run's outcome
    // (same source as the command return value's chain; cancelled stays out
    // of the red error area).
    const failureDetail = outcome.ok || outcome.cancelled
      ? null
      : String(outcome.error || '').trim() || null;
    // eslint-disable-next-line react-hooks/set-state-in-effect -- same cross-mount restore as the effect above: converge the stale in-progress phase with the outcome already recorded by the backend
    applyInstallRecord(activeAgent, current => ({
      ...current,
      phase: outcome.cancelled ? 'cancelled' : outcome.ok ? 'done' : 'failed',
    }));
    if (failureDetail) {
      setError(failureDetail);
    }
  }, [status, installPhase, busy, activeAgent, installLog, applyInstallRecord]);

  useEffect(() => {
    sectionMountedRef.current = true;
    const timers = noticeTimers.current; // stable Map instance for this mount
    return () => {
      sectionMountedRef.current = false;
      for (const timer of timers.values()) {
        window.clearTimeout(timer);
      }
      timers.clear();
    };
  }, []);

  const switchTo = async (providerId, official) => {
    runBusy(official ? 'official' : providerId);
    try {
      if (official) {
        await invokeTauri('switch_acp_provider_official', { agent: activeAgent });
      } else {
        await invokeTauri('switch_acp_provider', { agent: activeAgent, providerId });
      }
      // 草稿态的模型/配置快照来自旧 Provider 的会话上报：用新 Provider 的
      // 模型重写（选择器立即可见且名字正确）；恢复官方/无模型时失效快照。
      // Claude 按真实会话形态 seed 别名列表（default/sonnet/opus/haiku/fable，
      // 显示名为槽位映射值），草稿下拉里五个选项与真实会话一致。
      const switchedRecord = official
        ? null
        : (view && view.providers || []).find(provider => provider.id === providerId) || null;
      // kimi 未填 model 时 writer 会兜底写 KIMI_DEFAULT_MODEL（kimi-k3，
      // providers/mod.rs），seed 用同一兜底值而不是失效快照；
      // codex 无确定默认，仍失效。
      const switchedModel = switchedRecord
        ? switchedRecord.model || (activeAgent === 'kimi' ? 'kimi-k3' : null)
        : null;
      let modelEntries = null;
      let currentModel = switchedModel;
      if (switchedRecord && activeAgent === 'kimi' && switchedModel) {
        // kimi 上报的模型选项 id 是 config.toml 的 models 表名（pv-xxx-main）：
        // seed 必须用同一形态，否则会被中转激活时的 pv-* 过滤器清掉
        modelEntries = [{ id: `${providerId}-main`, name: switchedModel }];
        currentModel = `${providerId}-main`;
      }
      if (switchedRecord && activeAgent === 'claude' && switchedRecord.modelSlots) {
        const slots = switchedRecord.modelSlots;
        const fallbackName = switchedModel || slots.sonnet || slots.opus || '';
        if (fallbackName) {
          const nameFor = alias => (alias === 'default' ? fallbackName : (slots[alias] || fallbackName));
          modelEntries = ['default', 'sonnet', 'opus', 'haiku', 'fable']
            .map(alias => ({ id: alias, name: nameFor(alias) }));
          currentModel = 'default';
        }
      }
      reseedDraftControlsAfterProviderSwitch(activeAgent, currentModel, modelEntries);
      // reseed 只是即时占位：打一次性探针标记，对话页草稿态会真实连接一次
      // ACP 拉取新 Provider 的模型列表覆盖占位，之后恢复懒加载。
      markAcpModelsProbePending(activeAgent);
      notify(official ? copy.restoredOfficial : copy.switchOk);
      await refresh(true);
    } catch (e) {
      setError(String(e));
    } finally {
      clearBusy();
    }
  };

  const remove = async () => {
    // The agent that initiated the delete is independent of whether the user
    // leaves this settings section while waiting: parking/delivery is decided
    // by the tab at initiation time (P2-4).
    const agent = activeAgent;
    runBusy('delete');
    const providerId = deleteConfirm?.id;
    // 点击确认即关闭弹窗：失败时不留滞，错误直接显示在红错区（与卸载一致）。
    setDeleteConfirm(null);
    try {
      // 删除当前 Provider 会触发后端自动恢复官方：官方默认模型无法预知，
      // 快照失效（传 null）；删非当前 Provider 不影响草稿快照
      const deletingCurrent = Boolean(view && view.currentProviderId === providerId);
      const result = await invokeTauri('delete_acp_provider', { agent, providerId });
      if (deletingCurrent) {
        reseedDraftControlsAfterProviderSwitch(agent, null);
        // 删除当前 Provider 即回到官方：同样探一次拿官方真实模型列表。
        markAcpModelsProbePending(agent);
      }
      // Round-38 review item 2: the success toast belongs to the initiating
      // agent like everything else in this flow — a completion landing after
      // the user switched away used to toast A's success on B.
      notify(copy.deleted, 'ok', agent);
      // Deletion commits first: a keyring delete failure cannot fail the
      // command, so it comes back through the return value (keyringWarning).
      // It must be surfaced truthfully — otherwise the UI reports a successful
      // delete while an unclaimed secret is still left in the system keychain
      // (the CLI renders the same warning). The frontend renders it through the
      // three-locale i18n template instead of pasting backend copy into a toast.
      // The warning is one-time and previously lived only in component state:
      // leaving the section while the delete was pending unmounted its only
      // owner and the result was unrecoverable. Results queue by initiating
      // agent (round-32 review P2-2: a single pending slot let B's result
      // overwrite A's undelivered one), then the mounted consumer is notified:
      // while that agent's tab is still selected and mounted the delivery
      // happens immediately; a remount between initiation and completion
      // notifies the fresh instance through its registration; anything else
      // stays queued for the mount/tab-switch catch-up below.
      if (result?.keyringWarning) {
        const warning = String(copy.providerKeyringWarning || '').replace(
          '{provider}',
          () => providerId || '',
        );
        if (warning) {
          const queued = PENDING_DELETE_WARNINGS.get(agent) || [];
          queued.push(warning);
          PENDING_DELETE_WARNINGS.set(agent, queued);
          if (PENDING_DELETE_WARNING_CONSUMER) PENDING_DELETE_WARNING_CONSUMER();
        }
      }
      await refresh(true);
    } catch (e) {
      // Failure likewise belongs to the initiating agent: if the user has
      // switched to another tab, A's delete failure must not be written into
      // B's error area (same selection guard as uninstall).
      if (agent === activeAgentRef.current) {
        setError(String(e));
      }
    } finally {
      clearBusy();
    }
  };

  const installOrUpdate = async action => {
    // The agent that initiated the install is fixed for the duration of the
    // wait (round-32 review P2-3): completion is scoped to that agent, the
    // same way uninstall scopes its response. A late success after the user
    // switched tabs must not clear the selected tab's error — an import
    // rejection lives only in component state and no status refresh can
    // rebuild it — and a late failure must not write A's error into B's red
    // area. The initiating tab converges the outcome through the cross-mount
    // heal (the backend records install_finished), so the guarded paths lose
    // nothing.
    const agent = activeAgent;
    runBusy('install:' + agent);
    // A new run for this agent supersedes any outcome a previous one parked
    // (round-38 review item 3).
    PENDING_INSTALL_OUTCOMES.delete(agent);
    // Checking phase: backend runs preflight (source reachability / stale
    // residue) before the first acp:install-progress command event switches
    // this agent to installing. Reset and checking write only this agent's
    // own record (round-44 review item 1) without touching other tabs.
    applyInstallRecord(agent, () => ({ phase: 'checking', log: null }));
    try {
      // Install command resolves only when finished; refresh once upfront so
      // status.installing turns true immediately (cancel button + poller).
      const pending = invokeTauri('install_acp_agent', { agent, action: action || null });
      await refresh(true);
      await pending;
      if (agent === activeAgentRef.current && sectionMountedRef.current) {
        setError('');
        // Keep the final state on display (no auto-collapse): closing and
        // reopening the settings window still shows the result.
        applyInstallRecord(agent, current => ({ ...current, phase: 'done' }));
      } else {
        // Off-tab or unmounted completion (round-38 item 3 + round-44 item 1):
        // update only this agent's module cache entry (preserving its own log)
        // and park the terminal outcome so returning to this tab consumes it.
        writeInstallCache(agent, current => ({ ...current, phase: 'done' }));
        PENDING_INSTALL_OUTCOMES.set(agent, { phase: 'done', error: null });
      }
    } catch (e) {
      // Backend reports cancellation as a tagged failure; settle it as
      // cancelled without repeating a red error. On off-tab or unmounted
      // completion, update only this agent's cache entry and park the outcome
      // (the cross-mount heal cannot converge a pre-progress failure).
      if (agent === activeAgentRef.current && sectionMountedRef.current) {
        if (String(e).includes('install_cancelled')) {
          applyInstallRecord(agent, current => ({ ...current, phase: 'cancelled' }));
        } else {
          applyInstallRecord(agent, current => ({ ...current, phase: 'failed' }));
          setError(String(e));
        }
      } else {
        const terminalPhase = String(e).includes('install_cancelled') ? 'cancelled' : 'failed';
        writeInstallCache(agent, current => ({ ...current, phase: terminalPhase }));
        PENDING_INSTALL_OUTCOMES.set(agent, {
          phase: String(e).includes('install_cancelled') ? 'cancelled' : 'failed',
          error: String(e).includes('install_cancelled') ? null : String(e),
        });
      }
    } finally {
      clearBusy();
      await refresh(true);
    }
  };

  // 取消安装：后端按登记的 pid 杀安装进程树，等待侧以「安装已取消」收尾
  const cancelInstall = async () => {
    runBusy('cancel-install:' + activeAgent);
    try {
      await invokeTauri('cancel_acp_agent_install', { agent: activeAgent });
      // 已取消阶段保留展示（不自动收起）：重开窗口仍能看到结果。
      applyInstallRecord(activeAgent, current => ({ ...current, phase: 'cancelled' }));
      notify(copy.installCancelled);
      await refresh(true);
    } catch (e) {
      setError(String(e));
    } finally {
      clearBusy();
    }
  };

  const uninstall = async () => {
    // The agent that initiated the uninstall is fixed for the duration of
    // the wait: the response may return after the user has switched tabs, so
    // visible state must still be decided by the initiating tab (consistent
    // with loadAgent's current-selection guard); otherwise A's uninstall
    // result would overwrite B's display and clear B's error.
    const agent = activeAgent;
    runBusy('uninstall:' + agent);
    // 点击确认即关闭弹窗：后端失败（如运行中会话拦截/文件被占用）时弹窗
    // 不留滞，错误直接显示在红错区——否则弹窗盖住错误，看起来「点了没反应」。
    setUninstallConfirm(null);
    try {
      const next = await invokeTauri('uninstall_acp_agent', {
        agent,
        cleanup: uninstallConfirm?.cleanup,
      });
      // When another channel still has an install, the backend reports it
      // through status.error ("uninstalled but another copy remains");
      // credential-cleanup residue travels through the structured
      // keyring_cleanup_warning (three-locale i18n template). Both can occur
      // together and neither may be swallowed. Both are derived from `status`
      // at render time: a localized warning is never copied into the persisted
      // error state (otherwise stale copy lingers after a reinstall or a
      // language switch, and Retry cannot clear it).
      // The result belongs to the initiating agent: refresh ITS cache entry
      // (the payload a later tab switch hydrates from), then touch the
      // visible state only while that agent is still the selected tab — a
      // late response after the user switched away must not overwrite the
      // selected tab's status, clear its error, or toast A's success on B
      // (the same current-selection guard loadAgent applies). The trailing
      // refresh refreshes the tab actually selected now, mirroring loadAgent.
      if (next) {
        const cached = PROVIDER_SECTION_CACHE.get(agent) || {};
        PROVIDER_SECTION_CACHE.set(agent, { view: cached.view || null, status: next });
        if (agent === activeAgentRef.current) {
          setStatus(next);
          setError('');
          const cleanupWarning = keyringCleanupWarningText(next?.keyring_cleanup_warning, copy);
          if (!next?.error && !cleanupWarning) {
            notify(copy.uninstallDone);
          }
        }
      } else if (agent === activeAgentRef.current) {
        setError('');
      }
      await refresh(true);
    } catch (e) {
      // Failure likewise belongs to the initiating agent: if the user has
      // switched to another tab, A's uninstall failure must not be written
      // into B's error area (B's state is managed by its own load/refresh).
      if (agent === activeAgentRef.current) {
        setError(String(e));
      }
    } finally {
      clearBusy();
    }
  };

  const doExport = async () => {
    try {
      setExportJson(await invokeTauri('export_acp_providers', { agent: activeAgent }));
      setExportOpen(true);
    } catch (e) {
      setError(String(e));
    }
  };

  const doImport = async () => {
    runBusy('import');
    try {
      const result = await invokeTauri('import_acp_providers', {
        agent: activeAgent,
        json: importJson,
      });
      setImportOpen(false);
      setImportJson('');
      notify(copy.importDone(result));
      await refresh();
    } catch (e) {
      setError(String(e));
    } finally {
      clearBusy();
    }
  };

  const runInstallAction =
    status && status.installed
      ? status.update_available || status.update_required
        ? 'update'
        : null
      : status
        ? 'install'
        : null;

  // 安装进度阶段标签；进度卡只显示当前标签页 Agent 的日志（checking 阶段尚无
  // 日志时按 busy 匹配，避免切页后把别的 Agent 的进行中态渲染出来）。
  const phaseLabel = {
    checking: copy.phaseChecking,
    installing: copy.phaseInstalling,
    done: copy.phaseDone,
    failed: copy.phaseFailed,
    cancelled: copy.phaseCancelled,
  }[installPhase || ''];
  const showInstallLog =
    Boolean(installPhase) &&
    (installLog ? installLog.agent === activeAgent : busy === 'install:' + activeAgent);

  const cardStyle = `rounded-[20px] p-4 bg-[#F0F4F9] dark:bg-white/[0.05]`;
  // Provider badge chip: shared implementation in StatusChip.jsx (the badge variant keeps
  // this view's free-form tone class strings local to the call sites below).
  const badge = (label, tone) => <StatusChip variant="badge" toneClass={tone}>{label}</StatusChip>;
  const activeBadge = badge(copy.current, 'bg-[#007AFF]/15 text-[#007AFF] dark:text-[#64B5F6]');
  const officialBadge = badge(copy.official, 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400');

  const providers = (view && view.providers) || [];
  const isCurrent = id => (view && view.currentProviderId) === id;
  // 改动 1：进程 env 优先于配置文件——env 冲突存在时「当前/官方」徽标降格，
  // 避免「显示已切换、实际请求没走该 Provider」的误导。
  const envOverrides = (view && view.envConflicts && view.envConflicts.length > 0) || false;
  const currentBadge = envOverrides
    ? badge(copy.currentOverriddenByEnv, 'bg-amber-500/15 text-amber-600 dark:text-amber-400')
    : activeBadge;
  const officialBadgeEffective = envOverrides
    ? badge(copy.currentOverriddenByEnv, 'bg-amber-500/15 text-amber-600 dark:text-amber-400')
    : officialBadge;
  // 未启用的 Provider：灰色「未启用」标注，与当前/官方状态一眼可辨
  const inactiveBadge = badge(copy.notEnabled, 'bg-black/[0.06] text-gray-500 dark:bg-white/[0.08] dark:text-gray-400');

  return (
    <div data-testid="acp-providers-section" className="space-y-5">
      <p className="text-[13px] opacity-70 leading-relaxed">{copy.sectionDesc}</p>

      {/* Agent 标签页 */}
      <div className="flex gap-1.5">
        {AGENTS.map(agent => (
          <button type="button"
            key={agent.key}
            data-testid={`acp-agent-tab-${agent.key}`}
            onClick={() => setActiveAgent(agent.key)}
            className={`h-9 px-4 rounded-full text-[12px] font-semibold transition-colors ${
              activeAgent === agent.key
                ? 'bg-[#007AFF] text-white'
                : 'bg-[#F0F4F9] text-[#5F6368] dark:bg-white/[0.08] dark:text-[#C7C7CC]'
            }`}
          >
            {copy[`agent${agent.key[0].toUpperCase()}${agent.key.slice(1)}`]}
          </button>
        ))}
      </div>

      {/* 顶部提示区：红错 + 绿色通知统一吸顶（滚动到任何操作位置都可见）；
          同容器避免两者同时出现时各自吸顶互相重叠 */}
      {(displayedError || statusCleanupWarning || currentNotice) && (
        <div className="sticky top-0 z-10 space-y-2">
          {displayedError && (
            <div
              data-testid="acp-providers-error"
              role="alert"
              className={`rounded-xl px-3 py-2.5 text-[12px] text-red-500 shadow-lg backdrop-blur-md bg-[#FEF2F2]/95 dark:bg-[#2A1A1A]/95`}
            >
              {displayedError}
              <button type="button" onClick={() => refresh(true)} className="ml-2 underline">{copy.retry}</button>
            </div>
          )}
          {statusCleanupWarning && (
            <div
              data-testid="acp-providers-keyring-warning"
              role="status"
              aria-live="polite"
              className="flex items-start gap-1.5 rounded-xl px-3 py-2.5 text-[12px] shadow-lg backdrop-blur-md bg-[#FFFBEB]/95 text-amber-700 dark:bg-[#2A2110]/95 dark:text-amber-300"
            >
              <AlertTriangle size={14} className="mt-0.5 shrink-0" />
              <span>{statusCleanupWarning}</span>
            </div>
          )}
          {currentNotice && (
            <div
              data-testid="acp-providers-notice"
              role="status"
              aria-live="polite"
              className={
                currentNotice.kind === 'warn'
                  ? `flex items-start gap-1.5 rounded-xl px-3 py-2.5 text-[12px] shadow-lg backdrop-blur-md bg-[#FFFBEB]/95 text-amber-700 dark:bg-[#2A2110]/95 dark:text-amber-300`
                  : `rounded-xl px-3 py-2.5 text-[12px] shadow-lg backdrop-blur-md bg-[#F0FDF4]/95 text-emerald-700 dark:bg-[#0F2A1A]/95 dark:text-emerald-300`
              }
            >
              {currentNotice.kind === 'warn' && <AlertTriangle size={14} className="mt-0.5 shrink-0" />}
              <span>{currentNotice.message}</span>
            </div>
          )}
        </div>
      )}

      {/* env 冲突警告 */}
      {view && view.configUnreadable && (
        <div data-testid="acp-providers-unreadable-warning" className={`rounded-xl px-3 py-2.5 bg-red-500/[0.08] dark:bg-red-500/[0.1]`}>
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-red-600 dark:text-red-300">
            <AlertTriangle size={14} />
            {copy.configUnreadable}
          </div>
          <p className="mt-1 text-[11px] leading-relaxed opacity-80">{copy.configUnreadableDesc}</p>
        </div>
      )}

      {view && view.envConflicts && view.envConflicts.length > 0 && (
        <div data-testid="acp-providers-env-warning" className={`rounded-xl px-3 py-2.5 bg-amber-500/[0.12] dark:bg-amber-500/[0.1]`}>
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-amber-600 dark:text-amber-300">
            <AlertTriangle size={14} />
            {copy.envConflictTitle}
          </div>
          <p className="mt-1 text-[11px] leading-relaxed opacity-80">{copy.envConflictDesc}</p>
          {/* env 来源的生效值：非密值明文展示，凭据类只显示「已设置」（改动 5） */}
          {view.envEffectiveEntries && view.envEffectiveEntries.length > 0 ? (
            <div className="mt-1.5 space-y-1">
              {view.envEffectiveEntries.map(entry => (
                <div key={entry.key} className="flex items-baseline gap-2 min-w-0">
                  <span className="shrink-0 text-[11px] font-medium opacity-60">{entry.key}</span>
                  <span className="min-w-0 flex-1 truncate font-mono text-[11px] opacity-90">
                    {entry.secret ? copy.secretSet : entry.value}
                  </span>
                </div>
              ))}
            </div>
          ) : (
            <div className="mt-1.5 font-mono text-[11px] opacity-80">{view.envConflicts.join(', ')}</div>
          )}
        </div>
      )}

      {/* 外部中转配置（配置文件归因不到当前 Provider）：全局提示而非每卡黄标，
          避免用户误以为有人动过自己的配置 */}
      {view && view.externalActive && (
        <div className={`rounded-xl px-3 py-2.5 bg-amber-500/[0.12] dark:bg-amber-500/[0.1]`}>
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-amber-600 dark:text-amber-300">
            <AlertTriangle size={14} />
            {copy.external}
          </div>
          <p className="mt-1 text-[11px] leading-relaxed opacity-80">{copy.externalDesc}</p>
        </div>
      )}

      {/* 改动 2：生效中配置只读区（F4 可见化）——值来自实际 CLI 配置文件，
          不含任何凭据；官方登录态或配置不可解析时为空不渲染。 */}
      {view && view.effectiveEntries && view.effectiveEntries.length > 0 && (
        <div data-testid="acp-providers-effective" className={`rounded-[20px] p-4 bg-[#F0F4F9] dark:bg-white/[0.05]`}>
          <div className="text-[13px] font-semibold">{copy.effectiveTitle}</div>
          <div className="mt-2 space-y-1">
            {view.effectiveEntries.map(entry => (
              <div key={entry.key} className="flex items-baseline gap-2 min-w-0">
                <span className="shrink-0 text-[11px] font-medium opacity-60">{entry.key}</span>
                <span className="min-w-0 flex-1 truncate font-mono text-[11px] opacity-90">{entry.value}</span>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* 工具栏 */}
      <div className="flex items-center gap-2">
        <button type="button"
          data-testid="acp-provider-add"
          onClick={() => { setEditing(null); setFormOpen(true); }}
          className="h-9 px-4 rounded-full bg-[#007AFF] text-white text-[12px] font-semibold inline-flex items-center gap-1.5"
        >
          <Plus size={14} />
          {copy.addProvider}
        </button>
        <button type="button"
          data-testid="acp-provider-export"
          onClick={doExport}
          disabled={providers.length === 0}
          className="h-9 px-3 rounded-full text-[12px] font-medium border border-black/[0.08] dark:border-white/[0.12] inline-flex items-center gap-1.5 disabled:opacity-40"
        >
          <Download size={13} />
          {copy.export}
        </button>
        <button type="button"
          data-testid="acp-provider-import"
          onClick={() => setImportOpen(true)}
          className="h-9 px-3 rounded-full text-[12px] font-medium border border-black/[0.08] dark:border-white/[0.12] inline-flex items-center gap-1.5"
        >
          <Upload size={13} />
          {copy.import}
        </button>
        <button type="button"
          data-testid="acp-provider-refresh"
          onClick={() => refresh(true)}
          className="h-9 px-3 rounded-full text-[12px] font-medium border border-black/[0.08] dark:border-white/[0.12] inline-flex items-center gap-1.5"
        >
          <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
          {copy.recheck}
        </button>
      </div>

      {/* Provider 列表 */}
      {loading && !providers.length ? (
        <div className="text-[13px] opacity-60">{copy.loading}</div>
      ) : providers.length === 0 ? (
        <div className={`${cardStyle} text-center py-8`}>
          <div className="text-[14px] font-medium opacity-80">{copy.empty}</div>
          <div className="mt-1 text-[12px] opacity-50">{copy.emptyHint}</div>
        </div>
      ) : (
        <div className="space-y-2.5">
          {providers.map(provider => (
            <div key={provider.id} data-testid={`acp-provider-card-${provider.id}`} className={cardStyle}>
              <div className="flex items-start gap-3">
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <span className="text-[14px] font-semibold">{provider.name}</span>
                    {isCurrent(provider.id) ? currentBadge : inactiveBadge}
                  </div>
                  <div className="mt-1 font-mono text-[11px] opacity-60 truncate">{provider.baseUrl}</div>
                  {/* Keep the provider id visible on each card (round-44 review
                      item 3): uninstall cleanup failures name leftover records
                      by provider id in the status banner, so users need to
                      match those ids back to cards in this list. */}
                  <div data-testid={`acp-provider-id-${provider.id}`} className="mt-0.5 font-mono text-[10px] opacity-50 truncate">{provider.id}</div>
                  <div className="mt-2 flex items-center gap-2 flex-wrap">
                    {provider.model && (
                      <span className="rounded-md px-1.5 py-0.5 text-[10px] font-medium bg-black/[0.05] dark:bg-white/[0.08]">{provider.model}</span>
                    )}
                    <WireBadge wireApi={provider.wireApi} agent={activeAgent} copy={copy} />
                    <KeyDot hasCredential={provider.hasCredential} copy={copy} />
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-1.5">
                  {!isCurrent(provider.id) && (
                    <button type="button"
                      data-testid={`acp-provider-switch-${provider.id}`}
                      onClick={() => switchTo(provider.id, false)}
                      disabled={busyOnAgent || !provider.hasCredential}
                      title={provider.hasCredential ? undefined : copy.apiKeyHint}
                      className="h-8 px-3 rounded-full bg-[#007AFF] text-white text-[11px] font-semibold disabled:opacity-40 inline-flex items-center gap-1"
                    >
                      {busy === provider.id && <RefreshCw size={11} className="animate-spin" />}
                      {copy.switch}
                    </button>
                  )}
                  <button type="button"
                    data-testid={`acp-provider-edit-${provider.id}`}
                    onClick={() => { setEditing(provider); setFormOpen(true); }}
                    className="h-8 w-8 rounded-full flex items-center justify-center border border-black/[0.08] dark:border-white/[0.12]"
                    aria-label={copy.edit}
                  >
                    <Edit2 size={13} />
                  </button>
                  <button type="button"
                    data-testid={`acp-provider-delete-${provider.id}`}
                    onClick={() => setDeleteConfirm(provider)}
                    className="h-8 w-8 rounded-full flex items-center justify-center border border-black/[0.08] dark:border-white/[0.12] hover:text-red-500"
                    aria-label={copy.delete}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              </div>
            </div>
          ))}
        </div>
      )}

      {/* 官方登录态：官方生效时仅显示徽标；Provider 生效时提供「切回官方」 */}
      {view && (view.officialActive ? providers.length > 0 : true) && (
        <div className="flex items-center gap-2 text-[12px]">
          {officialBadgeEffective}
          {!view.officialActive && (
            <button type="button"
              data-testid="acp-provider-switch-official"
              onClick={() => switchTo(null, true)}
              disabled={busyOnAgent}
              className="h-8 px-3 rounded-full border border-black/[0.08] dark:border-white/[0.12] text-[11px] font-semibold disabled:opacity-40 inline-flex items-center gap-1"
            >
              {busy === 'official' && <RefreshCw size={11} className="animate-spin" />}
              {copy.restoreOfficial}
            </button>
          )}
        </div>
      )}

      {/* CLI 状态区 */}
      <div className={`${cardStyle} space-y-2`}>
        <div className="flex items-center gap-1.5 text-[13px] font-semibold">
          <Terminal size={14} />
          {copy.cliSection}
        </div>
        {status ? (
          <>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[12px] opacity-80">
              <span>{copy.version}: {status.version || copy.notInstalled}</span>
              <span className={status.authenticated ? 'text-emerald-600 dark:text-emerald-400' : 'text-amber-600 dark:text-amber-400'}>
                {status.authenticated ? copy.authenticated : copy.notAuthenticated}
              </span>
            </div>
            <div className="flex items-center gap-2">
              {runInstallAction && (
                <button type="button"
                  data-testid="acp-cli-install-update"
                  onClick={() => installOrUpdate(status.install_action)}
                  disabled={installing || busyOnAgent}
                  className="h-8 px-3.5 rounded-full bg-[#007AFF] text-white text-[11px] font-semibold disabled:opacity-50"
                >
                  {installing || busy === 'install:' + activeAgent ? copy.installing : runInstallAction === 'update' ? copy.update : copy.install}
                </button>
              )}
              {installing && (
                <button type="button"
                  data-testid="acp-cli-install-cancel"
                  onClick={cancelInstall}
                  disabled={busy === 'cancel-install:' + activeAgent}
                  className="h-8 px-3.5 rounded-full border border-red-500/30 text-red-500 text-[11px] font-semibold disabled:opacity-50"
                >
                  {copy.cancelInstall}
                </button>
              )}
              {status.installed && !status.authenticated && !loginWaiting && (
                <button type="button"
                  data-testid="acp-cli-login"
                  onClick={startLogin}
                  disabled={busyOnAgent}
                  className="h-8 px-3.5 rounded-full bg-[#007AFF] text-white text-[11px] font-semibold disabled:opacity-50"
                >
                  {copy.login}
                </button>
              )}
              {/* 登出的是官方账号：中转生效时禁用并提示，避免误当「登出中转」
                  把可切回官方的凭据登没了（kimi 走 provider remove，同规则） */}
              {status.installed && status.authenticated && (
                <button type="button"
                  data-testid="acp-cli-logout"
                  onClick={doLogout}
                  disabled={busyOnAgent || Boolean(view && !view.officialActive)}
                  title={view && !view.officialActive ? copy.logoutRelayDisabled : undefined}
                  className="h-8 px-3.5 rounded-full border border-black/[0.08] dark:border-white/[0.12] text-[11px] font-semibold disabled:opacity-50"
                >
                  {busy === 'logout:' + activeAgent ? copy.saving : copy.logout}
                </button>
              )}
              {status.installed && (
                <button type="button"
                  data-testid="acp-cli-uninstall"
                  onClick={() => setUninstallConfirm({ cleanup: false })}
                  disabled={busyOnAgent}
                  className="h-8 px-3.5 rounded-full border border-red-500/30 text-red-500 text-[11px] font-semibold disabled:opacity-50"
                >
                  {busy === 'uninstall:' + activeAgent ? copy.uninstallBusy : copy.uninstall}
                </button>
              )}
              <button type="button"
                onClick={recheck}
                disabled={recheckingOnAgent || busyOnAgent}
                className="h-8 px-3 rounded-full text-[11px] font-medium border border-black/[0.08] dark:border-white/[0.12] inline-flex items-center gap-1.5 disabled:opacity-50"
              >
                {recheckingOnAgent && <RefreshCw size={11} className="animate-spin" />}
                {recheckingOnAgent ? copy.rechecking : copy.recheck}
              </button>
            </div>
            {/* 安装进度：阶段标签 + 实际执行的命令行 + 输出最新一行（等宽截断） */}
            {showInstallLog && (
              <div data-testid="acp-cli-install-progress" className={`rounded-xl px-3 py-2.5 space-y-1.5 bg-black/[0.03] dark:bg-white/[0.05]`}>
                <div className="flex items-center gap-2 text-[12px] font-semibold">
                  {installPhase === 'checking' || installPhase === 'installing' ? (
                    <RefreshCw size={12} className="animate-spin" />
                  ) : installPhase === 'done' ? (
                    <span className="text-emerald-500">✓</span>
                  ) : installPhase === 'failed' ? (
                    <span className="text-red-500">✕</span>
                  ) : null}
                  {phaseLabel}
                </div>
                {installLog && installLog.command && (
                  <div className="flex items-center gap-1.5 font-mono text-[11px] opacity-70 min-w-0">
                    <span className="shrink-0">{copy.installCmd}:</span>
                    <span className="truncate" title={installLog.command}>{installLog.command}</span>
                  </div>
                )}
                {installLog && installLog.line && (
                  <div className="flex items-center gap-1.5 font-mono text-[11px] opacity-70 min-w-0">
                    <span className="shrink-0">{copy.installLatest}:</span>
                    <span className="truncate" title={installLog.line}>{installLog.line}</span>
                  </div>
                )}
              </div>
            )}
            {/* 登录引导：URL + （claude 的）授权码输入，轮询直到完成/失败 */}
            {loginWaiting && status && status.login_in_progress && (
              <div className={`rounded-xl px-3 py-2.5 space-y-2 bg-black/[0.03] dark:bg-white/[0.05]`}>
                <div className="flex items-center gap-2 text-[12px]">
                  <RefreshCw size={12} className="animate-spin" />
                  <span>{copy.loginWaiting}</span>
                  {status.login_url && (
                    <button type="button"
                      data-testid="acp-cli-login-open-url"
                      onClick={() => invokeTauri('open_acp_agent_login_url', { agentId: activeAgent }).catch(e => setError(String(e)))}
                      className="h-7 px-3 rounded-full bg-[#007AFF] text-white text-[11px] font-semibold"
                    >
                      {copy.openLoginUrl}
                    </button>
                  )}
                </div>
                {status.login_input_required && (
                  <div className="flex items-center gap-2">
                    <input
                      data-testid="acp-cli-login-code"
                      value={loginCode}
                      onChange={event => setLoginCode(event.target.value)}
                      placeholder={copy.loginCodePlaceholder}
                      className="h-8 flex-1 rounded-lg px-2.5 font-mono text-[12px] outline-none bg-black/[0.05] dark:bg-white/[0.07]"
                    />
                    <button type="button"
                      data-testid="acp-cli-login-submit"
                      onClick={submitLoginCode}
                      disabled={!loginCode.trim()}
                      className="h-8 px-3.5 rounded-full bg-[#007AFF] text-white text-[11px] font-semibold disabled:opacity-40"
                    >
                      {copy.submitCode}
                    </button>
                  </div>
                )}
              </div>
            )}
          </>
        ) : (
          <div className="text-[12px] opacity-60">{copy.loading}</div>
        )}
      </div>

      {/* 新增/编辑弹窗 */}
      {formOpen && (
        <ProviderFormModal
          agent={activeAgent}
          copy={copy}
          initial={editing}
          onClose={() => setFormOpen(false)}
          onSaved={() => refresh()}
          t={t}
        />
      )}

      {/* 删除确认 */}
      {deleteConfirm && (
        <CardConfirm
          title={copy.deleteTitle}
          desc={copy.deleteDesc(deleteConfirm.name)}
          confirmLabel={copy.deleteConfirm}
          cancelLabel={copy.cancel}
          confirmTestId="acp-provider-delete-confirm"
          confirmDisabled={busyOnAgent}
          onConfirm={remove}
          onCancel={() => setDeleteConfirm(null)}
          width="w-[min(400px,calc(100vw-24px))]"
        />
      )}

      {/* 卸载确认 */}
      {uninstallConfirm && (
        <CardConfirm
          title={copy.uninstallTitle.replace('{agent}', () => copy[`agent${activeAgent[0].toUpperCase()}${activeAgent.slice(1)}`])}
          desc={copy.uninstallDesc}
          confirmLabel={busy === 'uninstall:' + activeAgent ? copy.uninstallBusy : copy.uninstall}
          cancelLabel={copy.cancel}
          confirmTestId="acp-uninstall-confirm"
          confirmDisabled={busyOnAgent}
          onConfirm={uninstall}
          onCancel={() => setUninstallConfirm(null)}
          width="w-[min(420px,calc(100vw-24px))]"
        >
          <label className="mt-4 flex items-start gap-2 text-[12px] opacity-80 cursor-pointer">
            <input
              data-testid="acp-uninstall-cleanup"
              type="checkbox"
              checked={uninstallConfirm.cleanup}
              onChange={event => setUninstallConfirm(current => ({ ...current, cleanup: event.target.checked }))}
              className="mt-0.5"
            />
            <span>
              {copy.uninstallCleanup}
              <span className="block text-[11px] opacity-60">{copy.uninstallCleanupHint}</span>
            </span>
          </label>
        </CardConfirm>
      )}

      {/* 导出（含明文 key 警告） */}
      {exportOpen && (
        <TransferModalShell onClose={() => setExportOpen(false)}>
          <div className="flex items-start gap-2">
            <AlertTriangle size={17} className="mt-0.5 shrink-0 text-amber-500" />
            <div className="min-w-0 flex-1">
              <h3 className="text-[15px] font-semibold">{copy.exportWarningTitle}</h3>
              <p className="mt-1 text-[12px] leading-relaxed opacity-75">{copy.exportWarningDesc}</p>
            </div>
            <button type="button" onClick={() => setExportOpen(false)} className="h-8 w-8 rounded-full flex items-center justify-center hover:bg-black/[0.06] dark:hover:bg-white/[0.08]"><X size={15} /></button>
          </div>
          <textarea
            data-testid="acp-provider-export-json"
            readOnly
            value={exportJson}
            onFocus={event => event.target.select()}
            className="mt-4 h-56 w-full rounded-xl p-3 font-mono text-[11px] outline-none bg-black/[0.05] dark:bg-white/[0.06] resize-none custom-scrollbar"
          />
          <div className="mt-4 flex justify-end gap-2">
            <button type="button" onClick={() => setExportOpen(false)} className="h-9 px-4 rounded-full text-[13px] font-semibold border border-black/[0.08] dark:border-white/[0.12]">{copy.cancel}</button>
            {/* 不自动复制到剪贴板：明文 key 意外粘贴到聊天/网页有泄露风险，
                改为全选让用户主动复制 */}
            <button type="button"
              data-testid="acp-provider-export-select"
              onClick={event => { event.currentTarget.closest('div')?.previousElementSibling?.select(); }}
              className="h-9 px-4 rounded-full bg-[#007AFF] text-white text-[13px] font-semibold"
            >
              {copy.selectAll}
            </button>
          </div>
        </TransferModalShell>
      )}

      {/* 导入 */}
      {importOpen && (
        <TransferModalShell onClose={() => setImportOpen(false)}>
          <h3 className="text-[15px] font-semibold">{copy.import}</h3>
          {/* 导入同样可能含明文 key：来源信任警示（复审低危 6） */}
          <div className="mt-2 rounded-xl border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[12px] leading-relaxed">
            <span className="font-semibold">{copy.importWarningTitle}</span>
            <span className="opacity-70"> — {copy.importWarningDesc}</span>
          </div>
          <textarea
            data-testid="acp-provider-import-json"
            value={importJson}
            onChange={event => setImportJson(event.target.value)}
            placeholder='[{ "name": "...", "baseUrl": "...", "apiKey": "..." }]'
            className="mt-3 h-52 w-full rounded-xl p-3 font-mono text-[11px] outline-none bg-black/[0.05] dark:bg-white/[0.06] resize-none custom-scrollbar"
          />
          <div className="mt-4 flex justify-end gap-2">
            <button type="button" onClick={() => setImportOpen(false)} className="h-9 px-4 rounded-full text-[13px] font-semibold border border-black/[0.08] dark:border-white/[0.12]">{copy.cancel}</button>
            <button type="button"
              data-testid="acp-provider-import-confirm"
              onClick={doImport}
              disabled={busyOnAgent || !String(importJson || '').trim()}
              className="h-9 px-4 rounded-full bg-[#007AFF] text-white text-[13px] font-semibold disabled:opacity-50"
            >
              {busy === 'import' ? copy.saving : copy.import}
            </button>
          </div>
        </TransferModalShell>
      )}
    </div>
  );
}
/* eslint-enable sonarjs/cognitive-complexity -- legacy view; tracked separately */
