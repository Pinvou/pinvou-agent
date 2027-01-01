import React, { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { AlertTriangle, AppWindow, Archive, BookOpen, Check, ChevronDown, Database, Download, Edit2, ExternalLink, FileText, FolderOpen, GridIcon, IconList, ImageIcon, Package, Plus, PresentationIcon, RefreshCw, TableIcon, Trash2 } from '../../components/icons.jsx';
import { IosSearchField, IosSegmentedControl } from '../../components/IosControls.jsx';
import { bridge, useBridgeState } from '../../hooks/useBridge.js';
import { useIntervalWhen } from '../../hooks/useIntervalWhen.js';
import { OFFICE_HTML_STYLE } from '../../shared/artifact-utils.js';
import { FilePreviewModal } from '../artifacts/FilePreviewModal.jsx';
import { RemoteKnowledgeView } from '../remote-knowledge/RemoteKnowledgeView.jsx';
import { invokeTauri } from '../../platform/tauri/client.js';
import { resolveAppAssetUrl } from '../../shared/asset-url.mjs';
import { can, isWeb } from '../../shared/platform.js';
import { isImeComposing } from '../../shared/ime-guard.mjs';
import { formatBytes } from '../../shared/format-number.js';
import { formatLocalDate } from '../../shared/date-utils.js';
import { applyDocumentDelta, stableAccentColor } from '../../shared/knowledge-utils.js';
import { useOutsidePointerClose } from '../../components/ComposerPopover.jsx';

/**
 * Deliverable/output row record from `list_deliverable_index` (backend wire
 * shape).
 * @typedef {object} KnowledgeOutput
 * @property {string} path - Artifact file path.
 * @property {string} name - File name shown in lists and previews.
 * @property {string} [ext] - Lower-cased file extension.
 * @property {string} [category] - Output category key (web | doc | img | ppt).
 * @property {string} [sessionId] - Owning session id.
 * @property {number} [mtime] - Modification time embedded in preview cache keys.
 * @property {string} [source] - Producer source tag.
 */

/**
 * Cached output preview payload (`{ idle: true }` / `{ loading: true }` are
 * placeholder states; the remaining flavors map to the preview render branches).
 * @typedef {object} OutputPreview
 * @property {boolean} [idle] - No preview loaded yet.
 * @property {boolean} [loading] - Preview request in flight.
 * @property {'image' | 'html' | 'officeHtml' | 'text' | 'fallback'} [kind] - Preview flavor.
 * @property {string} [url] - Image/object URL for image previews.
 * @property {string} [html] - HTML document body for web/office previews.
 * @property {string} [text] - Plain text excerpt for text previews.
 * @property {string} [error] - Failure message for fallback previews.
 */

const kbCache = { scan: null, stats: null, types: [], loaded: false, colls: [], allDocs: [], embedInfo: null, model: null, outputs: [], outputsLoaded: false, outputsSkipped: [] };
// The document table (kb_documents) is paged at KB_DOCS_PAGE_SIZE with
// offset continuation, so the module-level cache keeps only a bounded
// slice of what has been loaded: a remount instantly shows the first
// rows and loadColls() re-fetches page 0 after mount, so the table does
// not stay resident for the window's lifetime after the view unmounts.
const KB_ALL_DOCS_CACHE_CAP = 2000;
const capCachedAllDocs = (docs) => (docs.length > KB_ALL_DOCS_CACHE_CAP ? docs.slice(0, KB_ALL_DOCS_CACHE_CAP) : docs);
// 知识库文档表分页页大小:kb_documents 支持 offset 翻页(后端排序键带 id 决胜,
// 相邻页全序稳定),替代原先 limit:0 的一次性拉取+整表渲染——扫描可覆盖 10 万+
// 文件,整表无虚拟化渲染会把视图卡死。「加载更多」逐页追加,数据始终可达。
const KB_DOCS_PAGE_SIZE = 200;
// 文件管理 kb_search 单页行数(首页+续页同值),超出走 (mtime, id) keyset 游标续页。
const KB_SEARCH_PAGE_SIZE = 200;

// Round-17 review P2: a terminal import receipt (e.g. a refused partial
// replace over a complete index) must stay reachable until it has actually
// been displayed. The pinned-progress state (pinnedJobId / receiptPending /
// idx) is component state: it dies when the whole view unmounts (main
// navigation, main.jsx renders the view per currentView) and every new
// pinImportJob resets it, so a receipt that landed while the skipped-files
// notice could not render (Files sub-tab, another top-level view) was
// silently discarded. This module-level store keeps unread receipts keyed by
// job id across unmounts and pin resets; entries are removed only once the
// notice has actually rendered them (one visible tick), never by merely
// starting another import.
const kbUnreadReceipts = new Map();
// Display payload across every unread receipt (a newer import can be pinned
// while an older receipt is still unread): refusal reasons merge per skipped
// item id, tail counts sum, and the newest receipt's metadata wins.
const mergedUnreadReceipt = () => {
  const entries = [...kbUnreadReceipts.values()];
  if (entries.length === 0) return null;
  const seen = new Set();
  const skippedFiles = [];
  let skippedFilesMore = 0;
  for (const receipt of entries) {
    for (const file of receipt.skippedFiles || []) {
      if (seen.has(file.itemId)) continue;
      seen.add(file.itemId);
      skippedFiles.push(file);
    }
    skippedFilesMore += typeof receipt.skippedFilesMore === 'number' ? receipt.skippedFilesMore : 0;
  }
  const latest = entries[entries.length - 1];
  return { ...latest, skippedFiles, skippedFilesMore };
};
// Round-17 review P2: the id of the most recent job this view started. A
// receipt can only be written by the poll's terminal tick, which dies with
// the component — an import that lands its refusal while the whole view is
// unmounted (main navigation) would otherwise leave nothing to recover it
// from. This marker survives the unmount, so the next mount re-pins the job
// and its named status read recovers the receipt (a refusal counts as done,
// so the global selector would surface an older failed job instead). It is
// cleared when that job's receipt has been displayed (hand-back) or when the
// named read proves the job is gone, and superseded by every pinImportJob.
let kbLastStartedJobId = null;
// Round-36 review P2: jobs this view started whose terminal receipt has not
// been collected yet. The poll only records a receipt its pinned read
// observes, so an import that lands its terminal state between two polls —
// after the user has already confirmed the next import — lost its refusal
// receipt: pinImportJob replaced the pinned id, the following ticks read only
// the new job, and the global selector favors a running job and then a newer
// completion, so the user kept searching the previous content with no
// indication that the replacement was skipped. Tracked ids survive the
// unmount (module scope, like kbLastStartedJobId); every tick sweeps them by
// ID until a read returns the terminal state (receipt into the unread store),
// the read proves the named lookup can never answer with this job again
// (foreign response), or the reads keep failing past the round-41 review P2
// retry budget (kbSweepReadFailures below — a single transient error is NOT
// removal and must not lose the receipt).
const kbTrackedImportJobs = new Set();
// Round-41 review P2: consecutive FAILED status reads per tracked id. A
// rejected read is NOT proof a job is gone — import_jobs.rs `read_state`
// propagates a transient store error through `kb_index_status` even while
// the job row still exists — so the sweep keeps tracking and retries on
// later ticks; only a job that keeps failing past this budget is treated as
// confirmed unreadable and stops being swept.
const KB_TRACKED_READ_FAILURE_LIMIT = 5;
const kbSweepReadFailures = new Map();

const MODEL_PROGRESS_RADIUS = 31;
const MODEL_PROGRESS_CIRCUMFERENCE = 2 * Math.PI * MODEL_PROGRESS_RADIUS;

function ModelProgressIndicator({ downloading, percent, label, onCancel, cancelLabel, cancelPending }) {
  if (!downloading) {
    return (
      <div className="flex flex-col items-center gap-2.5" role="status" aria-live="polite">
        <div className="relative h-[76px] w-[76px]" aria-hidden="true">
          <svg aria-hidden="true" className="h-full w-full animate-spin motion-reduce:animate-none" viewBox="0 0 76 76">
            <circle cx="38" cy="38" r={MODEL_PROGRESS_RADIUS} fill="none" stroke="currentColor" strokeWidth="6" className="text-[#edf0fa] dark:text-white/10" />
            <circle cx="38" cy="38" r={MODEL_PROGRESS_RADIUS} fill="none" stroke="currentColor" strokeWidth="6" strokeLinecap="round" strokeDasharray="48 147" className="text-[#5b6cf2]" />
          </svg>
        </div>
        <span className="text-[12.5px] font-semibold text-[#2f6beb] dark:text-[#A8C7FA]">{label}</span>
      </div>
    );
  }

  const progressOffset = MODEL_PROGRESS_CIRCUMFERENCE * (1 - percent / 100);
  return (
    <div className="flex flex-col items-center gap-2.5" role="status" aria-live="polite">
      <div
        className="relative h-[76px] w-[76px]"
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent}
        aria-valuetext={`${percent}%`}
      >
        <svg className="h-full w-full -rotate-90" viewBox="0 0 76 76" aria-hidden="true">
          <circle cx="38" cy="38" r={MODEL_PROGRESS_RADIUS} fill="none" stroke="currentColor" strokeWidth="6" className="text-[#edf0fa] dark:text-white/10" />
          <circle
            cx="38"
            cy="38"
            r={MODEL_PROGRESS_RADIUS}
            fill="none"
            stroke="currentColor"
            strokeWidth="6"
            strokeLinecap="round"
            strokeDasharray={MODEL_PROGRESS_CIRCUMFERENCE}
            strokeDashoffset={progressOffset}
            className="text-[#5b6cf2] transition-[stroke-dashoffset] duration-300 motion-reduce:transition-none"
          />
        </svg>
        <span className="absolute inset-0 flex items-center justify-center text-[17px] font-extrabold tabular-nums text-[#2f6beb] dark:text-[#A8C7FA]">
          {percent}<span className="ml-0.5 text-[10px] font-bold">%</span>
        </span>
      </div>
      <span className="text-[12.5px] font-semibold text-[#2f6beb] dark:text-[#A8C7FA]">{label}</span>
      {onCancel && (
        <button type="button" onClick={onCancel} disabled={!!cancelPending}
          aria-busy={cancelPending || undefined}
          className="rounded-full px-4 py-1.5 text-[12.5px] font-semibold bg-[#eceef7] text-[#3f4250] disabled:cursor-not-allowed disabled:opacity-60 dark:bg-white/10 dark:text-white">{cancelLabel}</button>
      )}
    </div>
  );
}

// ---- Artifact subcomponents (module scope: types stay stable across renders, avoiding per-render rebuilds that remount subtrees) ----
const FILE_ICON_BY_EXT = {
  html: '/file-icons/html.svg', htm: '/file-icons/html.svg', mhtml: '/file-icons/html.svg', mht: '/file-icons/html.svg',
  xml: '/file-icons/xml.svg', json: '/file-icons/code.svg', js: '/file-icons/code.svg', jsx: '/file-icons/code.svg', ts: '/file-icons/code.svg', tsx: '/file-icons/code.svg', css: '/file-icons/code.svg',
  xls: '/file-icons/xlsx.svg', xlsx: '/file-icons/xlsx.svg', csv: '/file-icons/csv.svg', ods: '/file-icons/xlsx.svg', et: '/file-icons/xlsx.svg',
  ppt: '/file-icons/pptx.svg', pptx: '/file-icons/pptx.svg', odp: '/file-icons/pptx.svg', dps: '/file-icons/pptx.svg',
  doc: '/file-icons/docx.svg', docx: '/file-icons/docx.svg', md: '/file-icons/txt.svg', txt: '/file-icons/txt.svg', rtf: '/file-icons/docx.svg', odt: '/file-icons/docx.svg', wps: '/file-icons/docx.svg',
  pdf: '/file-icons/pdf.svg',
  png: '/file-icons/photo.svg', jpg: '/file-icons/photo.svg', jpeg: '/file-icons/photo.svg', gif: '/file-icons/photo.svg', webp: '/file-icons/photo.svg', bmp: '/file-icons/photo.svg', svg: '/file-icons/photo.svg', heic: '/file-icons/photo.svg', fig: '/file-icons/photo.svg',
  zip: '/file-icons/zip.svg', rar: '/file-icons/zip.svg', '7z': '/file-icons/zip.svg', tar: '/file-icons/zip.svg', gz: '/file-icons/zip.svg',
};
/** @type {Record<string, string>} */
const FILE_ICON_BY_CAT = { web: '/file-icons/html.svg', doc: '/file-icons/docx.svg', img: '/file-icons/photo.svg', ppt: '/file-icons/pptx.svg' };
/**
 * @param {string} ext - File extension.
 * @param {string} [category] - Output category fallback.
 */
const fileIconSrc = (ext, category) => resolveAppAssetUrl(
  FILE_ICON_BY_EXT[(ext || '').toLowerCase()]
    || FILE_ICON_BY_CAT[category ?? '']
    || '/file-icons/genericfile.svg',
);
/** @param {{ meta: { color: string, label: string }, ext: string, category?: string }} props - Output file icon inputs. */
const OutputFileIcon = ({ meta, ext, category }) => {
  const lowerExt = String(ext || '').toLowerCase();
  const code = lowerExt.toUpperCase().slice(0, 4) || meta.label;
  const isImageIcon = category === 'img' || ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'svg', 'heic', 'fig'].includes(lowerExt);
  return (
    <span
      className="grid h-12 w-12 shrink-0 place-items-center overflow-hidden text-[10px] font-semibold tracking-[0.02em]"
      style={{ color: meta.color }}
    >
      <img src={fileIconSrc(ext, category)} alt="" loading="lazy" decoding="async" className={`${isImageIcon ? 'h-9 w-9' : 'h-10 w-10'} object-contain`} draggable={false} />
      <span className="sr-only">{code}</span>
    </span>
  );
};
/** @param {{ s: string, t: { kbStReady: string, kbStIndexing: string, kbStPending: string } }} props - Collection status and localized copy. */
const StatusPill = ({ s, t }) => {
  /** @type {Record<string, string[]>} */
  const map = { ready: ['●', t.kbStReady, 'text-[#18a957] dark:text-[#7DD3A8]'], indexing: ['◐', t.kbStIndexing, 'text-[#0B57D0] dark:text-[#A8C7FA]'], pending: ['○', t.kbStPending, 'text-[#c98a00] dark:text-[#E8C468]'] };
  const v = map[s] || map.ready;
  return <span className={`text-[12px] font-medium ${v[2]}`}>{v[0]} {v[1]}</span>;
};
/**
 * Artifact action button group (shared by grid cards and list rows).
 * - `compact`: inline layout (right-aligned, no mt-3); `small`: 12px text tier (original size of in-row buttons);
 * - `stopPropagation`: when the whole row opens the preview, button clicks no longer bubble into the row click;
 * - `wrapperClassName`: overrides the container class (list rows need a shrink-0 layout).
 * @param {{ o: KnowledgeOutput, compact?: boolean, small?: boolean, stopPropagation?: boolean, wrapperClassName?: string, t: { kbOutContinue: string, kbOutNewProject: string, kbOutOpenFolder: string, uiKnowledge: { downloadOutput: string } }, continueOutput: (output: KnowledgeOutput) => void, newOutputProject: (output: KnowledgeOutput) => void, openFolder: (path: string) => void, canOpenSystemFiles?: boolean, canDownloadArtifacts?: boolean }} props - Output row actions and their handlers.
 */
const OutputActions = ({ o, compact, small, stopPropagation, wrapperClassName, t, continueOutput, newOutputProject, openFolder, canOpenSystemFiles, canDownloadArtifacts }) => {
      const guarded = (fn) => (stopPropagation ? (e) => { e.stopPropagation(); fn(); } : fn);
      const textBtn = `${small ? 'h-8 rounded-[9px] px-2.5 text-[12px]' : 'h-8 px-2.5 rounded-[9px] text-[13px]'} font-medium transition-colors active:opacity-70`;
      return (
      <div className={wrapperClassName || `flex items-center gap-1 ${compact ? 'justify-end' : 'mt-3'}`}>
        <button type="button" onClick={guarded(() => continueOutput(o))}
          className={`${textBtn} text-[#007AFF] hover:bg-[#007AFF]/10 dark:text-[#0A84FF] dark:hover:bg-[#0A84FF]/10`}>
          {t.kbOutContinue}
        </button>
        <button type="button" onClick={guarded(() => newOutputProject(o))}
          className={`${textBtn} text-[#3A3A3C] hover:bg-[#F2F2F7] dark:text-[#D1D1D6] dark:hover:bg-white/[0.08]`}>
          {t.kbOutNewProject}
        </button>
        {canOpenSystemFiles && (
          <button type="button" title={t.kbOutOpenFolder} onClick={guarded(() => openFolder(o.path))}
            className={`grid h-8 w-8 place-items-center rounded-[9px] transition-colors active:opacity-70 text-[#3A3A3C] hover:bg-[#F2F2F7] dark:text-[#C7C7CC] dark:hover:bg-white/[0.08]`}>
            <FolderOpen size={15} />
          </button>
        )}
        {isWeb && canDownloadArtifacts && bridge.artifacts.downloadArtifact && (
          <button type="button" title={t.uiKnowledge.downloadOutput} onClick={guarded(() => bridge.artifacts.downloadArtifact(o.path, o.sessionId))}
            className={`grid h-8 w-8 place-items-center rounded-[9px] transition-colors active:opacity-70 text-[#3A3A3C] hover:bg-[#F2F2F7] dark:text-[#C7C7CC] dark:hover:bg-white/[0.08]`}>
            <Download size={15} />
          </button>
        )}
      </div>
      );
    };
// ---- Shared mini-widgets within this feature (module scope: element types stable across renders, avoiding per-render rebuilds that remount subtrees) ----
/** Whole-row shell classes shared by the file table / artifact list (row click opens the preview). */
const TABLE_ROW_CLASS = 'group py-4 border-b cursor-pointer border-b-[rgba(198,198,200,.5)] dark:border-b-[#38383A]';
/** Sort shared by the file table / artifact list: primary key mtime (dir asc/desc), ties broken by name via localeCompare for a stable order. */
const sortByTimeDesc = (list, dir) => {
  const d = dir === 'asc' ? 1 : -1;
  return [...list].sort((a, b) => {
    const byTime = ((a.mtime || 0) - (b.mtime || 0)) * d;
    if (byTime) return byTime;
    return String(a.name || '').localeCompare(String(b.name || ''));
  });
};
/** Category chip row (shared by file-type cards / artifact categories): horizontally scrolling container + rounded active chips, optional count column. */
const ChipTabs = ({ items, value, onChange, countOf }) => (
  <div className="flex overflow-x-auto gap-2 no-scrollbar scroll-smooth">
    {items.map((c) => {
      const on = value === c.key;
      return (
        <button type="button" key={c.key} onClick={() => onChange(c.key)}
          className={"h-7 whitespace-nowrap shrink-0 text-[13px] px-3 rounded-full font-semibold transition-colors " + (on ? 'bg-[#3A3A3C] dark:bg-[#fff] text-[#fff] dark:text-[#000]' : 'bg-[#F2F2F7] dark:bg-[#2C2C2E] text-[#000] dark:text-[#fff]')}>
          {c.label}
          {countOf ? <span className="ml-1.5 opacity-70">{countOf(c).toLocaleString()}</span> : null}
        </button>
      );
    })}
  </div>
);
/** Loading skeleton row (shared by file / artifact lists): icon placeholder block + gray bars with per-row decreasing width; params match both original styles. */
const SkeletonRows = ({ panelClassName, panelStyle, icon = 'w-7 h-7', start = 60, step = 6 }) => (
  <div className={`rounded-2xl overflow-hidden ${panelClassName}`} style={panelStyle}>
    {Array.from({ length: 6 }).map((_, i) => (
      <div key={i} className="flex items-center gap-3 px-5 py-3 border-b border-gray-400/10 last:border-0">
        <div className={`${icon} rounded-lg shrink-0 animate-pulse bg-black/[0.07] dark:bg-white/10`} />
        <div className={`flex-1 h-3 rounded animate-pulse bg-black/[0.07] dark:bg-white/10`} style={{ maxWidth: `${start - i * step}%` }} />
      </div>
    ))}
  </div>
);
/** Artifact empty state (3 call sites): Archive icon block + primary/secondary copy; the compact variant (no list-filter hits) gets its reset button via the caller's action. */
const KbEmptyState = ({ muted, card, ink, title, hint, action, compact }) => (
  <div className={`text-center ${compact ? 'py-14' : 'py-20'} ${muted}`}>
    <div className={`${compact ? 'w-12 h-12 mx-auto rounded-2xl grid place-items-center mb-3' : 'w-14 h-14 mx-auto rounded-2xl grid place-items-center mb-4'} ${card}`}><Archive size={compact ? 20 : 24} /></div>
    <p className={`${compact ? 'text-[14px] font-bold mb-3' : 'text-[15px] font-bold mb-1'} ${ink}`}>{title}</p>
    {hint ? <p className="text-[13px]">{hint}</p> : null}
    {action || null}
  </div>
);
/** Header time-sort button (shared by file table / artifact list): click toggles asc/desc, chevron rotates accordingly. */
const SortableTimeHeader = ({ t, dir, onToggle, justifySelfStart }) => (
  <button
    type="button"
    onClick={onToggle}
    className={`inline-flex w-fit ${justifySelfStart ? 'justify-self-start ' : ''}items-center gap-1 rounded-[8px] py-1 transition-colors hover:text-[#1D1D1F] dark:hover:text-[#E5E5EA]`}
  >
    <span>{t.kbColTime}</span>
    <ChevronDown size={13} className={`transition-transform ${dir === 'asc' ? 'rotate-180' : ''}`} />
  </button>
);
/**
 * Knowledge modal shell (shared by four sites: delete collection / remove-document confirm / new collection / add-to-collection):
 * translucent backdrop closes on click, content stops propagation; confirmDoc needs role="dialog" semantics,
 * the add-to-collection popover is 380 wide and the rest 400 — all carried by props.
 */
const KbDialog = ({ onClose, testId, role, ariaModal, width = 'w-[400px]', children }) => (
  // biome-ignore lint/a11y/useKeyWithClickEvents: background click-to-close layer; keyboard path handled by the in-modal cancel button
  // biome-ignore lint/a11y/noStaticElementInteractions: background click-to-close layer; non-interactive container
  <div data-testid={testId} className="absolute inset-0 z-50 flex items-center justify-center bg-black/40 p-4" onClick={onClose}>
    {/* biome-ignore lint/a11y/useKeyWithClickEvents: click-bubbling stop layer; keyboard events need no bubbling */}
    {/* biome-ignore lint/a11y/noStaticElementInteractions: click-bubbling stop layer; non-interactive container */}
    {/* biome-ignore lint/a11y/useAriaPropsSupportedByRole: aria-modal follows the prop-provided role (confirmDoc passes role dialog); static analysis cannot see the dynamic role */}
    <div role={role} aria-modal={ariaModal} onClick={(e) => e.stopPropagation()} className={`${width} max-w-full rounded-2xl p-6 bg-white dark:bg-[#1E1F20]`}>
      {children}
    </div>
  </div>
);
/** @returns {boolean} Whether IntersectionObserver is available in the current window. */
const hasIntersectionObserver = () => typeof window !== 'undefined' && 'IntersectionObserver' in window;
/** @param {{ o: KnowledgeOutput, onOpen?: () => void, outPreviewCache: { current: Record<string, OutputPreview> }, runQueuedPreview: (job: () => Promise<OutputPreview>) => Promise<OutputPreview>, rememberOutPreview: (key: string, preview: OutputPreview) => void, outCatMeta: (category: string | undefined) => { icon?: import('react').ComponentType<{ size?: number }>, color: string } }} props - Output preview inputs and shared cache helpers. */
const OutputLivePreview = ({ o, onOpen, outPreviewCache, runQueuedPreview, rememberOutPreview, outCatMeta }) => {
        const ext = String(o.ext || '').toLowerCase();
        const outputSessionId = o.sessionId || null;
        const cacheKey = `${outputSessionId || ''}|${o.path}|${o.mtime || 0}`;
        const boxRef = useRef(null);
        // Environments without IntersectionObserver count as visible directly (lazy init, equivalent to the old synchronous fallback inside the effect).
        const [visible, setVisible] = useState(() => !hasIntersectionObserver());
        const [pv, setPv] = useState(() => /** @type {OutputPreview} */ (outPreviewCache.current[cacheKey] || { idle: true }));
        const title = o.name.replace(/\.[^.]+$/, '');
        const [frameReady, setFrameReady] = useState(false);
        useEffect(() => {
          const node = boxRef.current;
          if (!node || !hasIntersectionObserver()) return;
          const io = new IntersectionObserver((entries) => {
            if (entries.some((e) => e.isIntersecting)) {
              setVisible(true);
              io.disconnect();
            }
          }, { rootMargin: '0px', threshold: 0.08 });
          io.observe(node);
          return () => io.disconnect();
        }, [cacheKey]);
        useEffect(() => {
          let alive = true;
          const hit = outPreviewCache.current[cacheKey];
          // eslint-disable-next-line react-hooks/set-state-in-effect -- sync the snapshot from the external preview cache at mount to avoid preview flicker
          if (hit) { setPv(hit); return () => { alive = false; }; }
          if (!visible) { setPv({ idle: true }); return () => { alive = false; }; }
          // 本机知识文件不是 Session 产物；Web 端不读取任意主机路径。
          if (isWeb) { setPv({ kind: 'fallback' }); return () => { alive = false; }; }
          setPv({ loading: true });
          setFrameReady(false);
          const timer = setTimeout(() => {
          runQueuedPreview(async () => {
            const freshHit = outPreviewCache.current[cacheKey];
            if (freshHit) return freshHit;
            try {
              /** @type {OutputPreview | null} */
              let next = null;
              if (o.category === 'img' && bridge.artifacts.readArtifactImageB64) {
                next = { kind: 'image', url: await bridge.artifacts.readArtifactImageB64(o.path, outputSessionId) };
              } else if (ext === 'pptx' && bridge.artifacts.readArtifactThumbnail) {
                const thumb = await bridge.artifacts.readArtifactThumbnail(o.path, outputSessionId);
                next = thumb ? { kind: 'image', url: thumb } : null;
              }
              if (!next && (o.category === 'web' || ext === 'html' || ext === 'htm') && bridge.artifacts.readArtifactText) {
                next = { kind: 'html', html: await bridge.artifacts.readArtifactText(o.path, outputSessionId) };
              }
              if (!next && ['docx', 'doc', 'odt', 'rtf'].includes(ext) && bridge.artifacts.renderArtifactVisual) {
                const visual = await bridge.artifacts.renderArtifactVisual(o.path, outputSessionId);
                if (visual && visual.mode === 'html' && visual.html) {
                  next = { kind: 'officeHtml', html: visual.html + OFFICE_HTML_STYLE };
                }
              }
              if (!next && ['md', 'markdown', 'txt', 'csv', 'json', 'log'].includes(ext) && bridge.artifacts.readArtifactText) {
                const text = await bridge.artifacts.readArtifactText(o.path, outputSessionId);
                next = { kind: 'text', text: text.slice(0, 1600) };
              }
              if (!next) next = { kind: 'fallback' };
              rememberOutPreview(cacheKey, next);
              return next;
            } catch (e) {
              const next = /** @type {OutputPreview} */ ({ kind: 'fallback', error: String(e) });
              rememberOutPreview(cacheKey, next);
              return next;
            }
          }).then((/** @type {OutputPreview} */ next) => { if (alive) setPv(next); });
          }, 80);
          return () => { alive = false; clearTimeout(timer); };
      // eslint-disable-next-line react-hooks/exhaustive-deps -- dependency list manually reviewed: this effect only needs the listed deps; completing it would cause duplicate requests or polling loops
        }, [cacheKey, visible, o.path, o.category, ext, outputSessionId, runQueuedPreview, rememberOutPreview]);

        const shell = (children) => (
          // biome-ignore lint/a11y/noStaticElementInteractions: conditional role=button + onKeyDown are below; static analysis cannot see the dynamic role
          <div ref={boxRef} onClick={onOpen} role={onOpen ? 'button' : undefined} tabIndex={onOpen ? 0 : undefined}
            onKeyDown={(e) => { if (onOpen && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); onOpen(); } }}
            className={`h-[164px] m-2 rounded-[15px] overflow-hidden relative bg-[#111216] ring-1 ring-white/[0.045] ${onOpen ? 'cursor-pointer' : ''}`}>
            {children}
          </div>
        );
        if (pv.idle || pv.loading) return shell(
          <div className="absolute inset-0 p-6">
            <div className="h-[13px] w-[68%] rounded-full bg-white/15 animate-pulse mb-4"></div>
            <div className="h-2 w-[88%] rounded-full bg-white/10 animate-pulse mb-2.5"></div>
            <div className="h-2 w-[76%] rounded-full bg-white/10 animate-pulse mb-2.5"></div>
            <div className="h-2 w-[54%] rounded-full bg-white/10 animate-pulse"></div>
          </div>
        );
        if (pv.kind === 'image') return shell(<img src={pv.url} alt="" decoding="async" className="w-full h-full object-cover" />);
        if (pv.kind === 'html') return shell(
          <>
            {!frameReady && <div className="absolute inset-0 bg-[#15171a]"></div>}
            <iframe title={o.name} sandbox="allow-same-origin" scrolling="no" srcDoc={outputPreviewDoc(pv.html)} onLoad={() => setTimeout(() => setFrameReady(true), 80)}
              className={`absolute inset-0 w-[200%] h-[200%] origin-top-left scale-50 bg-[#15171a] pointer-events-none border-0 transition-opacity duration-300 ${frameReady ? 'opacity-100' : 'opacity-0'}`}
              style={{ colorScheme: 'dark' }} />
          </>
        );
        if (pv.kind === 'officeHtml') return shell(
          <>
            {!frameReady && <div className="absolute inset-0 bg-white"></div>}
            <iframe title={o.name} sandbox="allow-same-origin" scrolling="no" srcDoc={outputPreviewDoc(pv.html, true)} onLoad={() => setTimeout(() => setFrameReady(true), 80)}
              className={`absolute inset-0 w-[200%] h-[200%] origin-top-left scale-50 bg-white pointer-events-none border-0 transition-opacity duration-300 ${frameReady ? 'opacity-100' : 'opacity-0'}`}
              style={{ colorScheme: 'light' }} />
          </>
        );
        if (pv.kind === 'text') {
          const lines = String(pv.text || '').split(/\r?\n/).filter(Boolean).slice(0, 8);
          return shell(
            <div className="absolute inset-0 p-5 font-mono text-[11px] leading-relaxed text-[#9aa2ad] overflow-hidden">
              <b className="block text-[#e7eaf0] text-[14px] mb-3 truncate"># {title}</b>
              {lines.map((line, i) => <p key={i} className={`m-0 mb-1.5 truncate ${i % 2 ? 'text-[#6e747e]' : ''}`}>{line}</p>)}
            </div>
          );
        }
        const meta = outCatMeta(o.category);
        const Icon = meta.icon || FileText;
        return shell(
          <div className="absolute inset-0 grid place-items-center" style={{ color: meta.color }}>
            <div className="w-16 h-16 rounded-2xl grid place-items-center" style={{ background: meta.color + '24' }}><Icon size={30} /></div>
          </div>
        );
      };


      // eslint-disable-next-line sonarjs/cognitive-complexity -- KnowledgeView aggregates the knowledge-base and outputs sub-views in one file; splitting needs a dedicated design; complexity tracked via this suppression for now
    const KnowledgeView = ({ theme, t, mode }) => {
      // mode='outputs' 时作为一级「产出物」视图独立渲染:固定 output 段,隐藏段切换,显示自己的标题。
      const outputsOnly = mode === 'outputs';
      const isDark = theme === 'dark';
      const bs = useBridgeState(['knowledge', 'chat', 'platform']); // 取知识模型进度、当前产物与平台能力快照
      const canDownloadArtifacts = !isWeb || can('artifactDownload');
      const canPickHostFiles = !isWeb || can('hostFilePicker');
      const canOpenSystemFiles = !isWeb && can('externalSystemOpen');
      const canInstallKbModel = can('localModelSetup') && can('dependencyInstall');
      // Remote/shared knowledge is a desktop-only surface: its bootstrap and
      // publish flows invoke remote_kb_*/shared_kb_* commands that are absent
      // from the Web access policy, so hide the tab and never mount the view on Web.
      const canUseRemoteKnowledge = !isWeb;
      // 本地 embedding 平台门控（get_platform_capabilities.localEmbedSupported）：linux/loongarch64
      // 编译期即无 ort-sys/fastembed 制品，嵌入请求只会得到「平台不支持」。快照未到达前按
      // false 兜底（fail closed），宁可先隐藏下载入口也不渲染一个必然失败的按钮。
      const localEmbedSupported = !!(((bs && bs.platformCapabilities) || {}).localEmbedSupported);

      const [sub, setSub] = useState(outputsOnly ? 'output' : 'kb'); // 'output' | 'files' | 'kb' | 'remote'；统一知识库入口默认落本地知识库

      // ---------- 共用 ----------
      const openFile = (p) => canOpenSystemFiles ? invokeTauri('open_in_system', { path: p }).catch(() => {}) : Promise.resolve(false);
      const openFolder = (p) => canOpenSystemFiles ? invokeTauri('open_containing_folder', { path: p }).catch(() => {}) : Promise.resolve(false);
      // Byte / date formatting consolidated into shared (formatBytes GB tier unified from 2 decimals to 1; fmtDate takes seconds and converts to ms).
      const fmtSize = (b) => formatBytes(b, { missing: '' });
      const fmtDate = (s) => formatLocalDate(s ? s * 1000 : null);
      const fmtOutputDate = (s) => {
        if (!s) return '';
        const d = new Date(s * 1000), now = new Date(), p = (n) => String(n).padStart(2, '0');
        const sameDay = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
        if (sameDay) return `${t.kbOutTodayPrefix} ${p(d.getHours())}:${p(d.getMinutes())}`;
        const age = now.getTime() - d.getTime();
        if (age >= 0 && age < 7 * 86400000) return `${t.kbOutWeekdays[d.getDay()]} ${p(d.getHours())}:${p(d.getMinutes())}`;
        return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
      };
      const muted = 'text-[#444746] dark:text-[#C4C7C5]';
      const card = 'bg-[#F0F4F9] dark:bg-[#1E1F20]';
      const cardHover = 'hover:bg-[#F0F4F9] dark:hover:bg-[#1E1F20]';
      const iconHover = 'hover:bg-[#E1E5EA] dark:hover:bg-[#333537]';
      const accent = 'bg-[#0B57D0] text-white dark:bg-[#A8C7FA] dark:text-[#062E6F]';
      const soft = 'bg-[#F0F4F9] hover:bg-[#E1E5EA] text-[#0B57D0] dark:bg-[#1E1F20] dark:hover:bg-[#333537] dark:text-[#A8C7FA]';
      const ink = 'text-[#1F1F1F] dark:text-[#E3E3E3]';
      // 设计稿白卡:白底 + 细边框 + 柔阴影(本页文件/知识库卡片专用,区别于全局灰底 card)
      const panel = 'bg-white border border-[#ececf1] dark:bg-[#1E1F20] dark:border-white/10';
      const panelHover = 'hover:border-[#dfe4f5] dark:hover:border-white/20';
      // P2 残留:inline-style boxShadow(boxShadow 含 rgba 非纯色,规则 C/D 留 P2);仍依赖 isDark。
      const panelShadow = isDark ? {} : { boxShadow: '0 1px 2px rgba(24,24,40,.04), 0 8px 24px rgba(24,24,40,.04)' };
      // 文件类型 → 配色(对齐设计稿的彩色 ext 方块/类型卡)
      const EXT_COLOR = { doc:'#2f6beb',docx:'#2f6beb',md:'#5a6acf',txt:'#8a8a9a',rtf:'#2f6beb',odt:'#2f6beb',wps:'#2f6beb',html:'#2f6beb',htm:'#2f6beb',mhtml:'#2f6beb',mht:'#2f6beb',
        xls:'#18a957',xlsx:'#18a957',csv:'#18a957',ods:'#18a957',et:'#18a957',
        ppt:'#e0773a',pptx:'#e0773a',odp:'#e0773a',dps:'#e0773a',pdf:'#d63a3a',
        png:'#d6589a',jpg:'#d6589a',jpeg:'#d6589a',gif:'#d6589a',webp:'#d6589a',bmp:'#d6589a',svg:'#d6589a',heic:'#d6589a',fig:'#d6589a',
        zip:'#8a6ad6',rar:'#8a6ad6','7z':'#8a6ad6',tar:'#8a6ad6',gz:'#8a6ad6' };
      const extOf = (f) => (f.ext || (f.name && f.name.includes('.') ? f.name.split('.').pop() : '') || '').toLowerCase();
      const extColor = (e) => EXT_COLOR[e] || '#8a8a9a';
      const extLabel = (e) => (e || '?').toUpperCase().slice(0, 4);
      const CAT_COLOR = { all:'#6a6a78', doc:'#2f6beb', sheet:'#18a957', ppt:'#e0773a', pdf:'#d63a3a', img:'#d6589a', zip:'#8a6ad6' };
      // 每个类型卡的独立图标(对齐设计稿,不再全用 FileText)
      const CAT_ICON = { all:GridIcon, doc:FileText, sheet:TableIcon, ppt:PresentationIcon, pdf:FileText, img:ImageIcon, zip:Archive };
      // knowledge -> stable color by category/name (matches the mock's colorful card icons); coloring lives in shared, this page passes its 9-color extended palette.
      const COLL_PALETTE = ['#3f7bf0','#7b5fe6','#1aa07a','#d6873e','#d6589a','#4b7bd6','#e0903a','#2b9d7a','#7d6ae6'];
      const collColor = (c) => stableAccentColor(c && (c.category || c.name), COLL_PALETTE);

      // ================= 产出物 =================
      const [outputs, setOutputs] = useState(kbCache.outputs);
      const [outputsLoaded, setOutputsLoaded] = useState(kbCache.outputsLoaded);
      // Session records the backend index could not scan (over the 32 MiB
      // read cap, unreadable, or unparseable). Their deliverables are absent
      // from `outputs`, so this partial-result signal must surface — an
      // oversized record silently shrinking the panel must not read as a
      // successful empty index (round-4 review).
      const [outputsSkipped, setOutputsSkipped] = useState(kbCache.outputsSkipped);
      // True when the last index refresh REJECTED (sessions root unreadable,
      // transport down) — a total scan failure, distinct from the partial
      // `outputsSkipped` signal above. The last successful table stays
      // rendered underneath; a rejection must not read as a clean empty
      // index (round-7 review P2).
      const [outputsScanError, setOutputsScanError] = useState(false);
      const [outCat, setOutCat] = useState('all');
      const [outQuery, setOutQuery] = useState('');
      const [outView, setOutView] = useState('list');
      const [outSortDir, setOutSortDir] = useState('desc');
      const [outputPreview, setOutputPreview] = useState(null);
      const outPreviewCache = useRef({});
      // Preview results can reach several MB (full-text office HTML /
      // image base64) and keys embed mtime — every file rewrite yields a
      // new key. An entry cap alone misses the "few huge entries" axis:
      // 48 × several MB can still reach hundreds of MB. Dual cap: entries
      // + cumulative byte budget, evicting oldest-first by insertion
      // order.
      const MAX_OUT_PREVIEW_CACHE = 48;
      const MAX_OUT_PREVIEW_CACHE_BYTES = 32 * 1024 * 1024;
      const outPreviewValueBytes = (v) => {
        if (!v) return 0;
        if (typeof v.url === 'string') return v.url.length;
        if (typeof v.html === 'string') return v.html.length;
        if (typeof v.text === 'string') return v.text.length;
        return 256;
      };
      const rememberOutPreview = useCallback((key, value) => {
        const cache = outPreviewCache.current;
        if (cache[key]) { cache[key] = value; return; }
        cache[key] = value;
        let keys = Object.keys(cache);
        let totalBytes = keys.reduce((sum, k) => sum + outPreviewValueBytes(cache[k]), 0);
        // Either budget being exceeded evicts from the oldest entries
        // (earliest in insertion order); stale entries with old mtimes of
        // the same artifact are included. A single entry over the byte
        // budget leaves at most 1 entry.
        while (keys.length > 1
          && (keys.length > MAX_OUT_PREVIEW_CACHE || totalBytes > MAX_OUT_PREVIEW_CACHE_BYTES)) {
          const oldest = keys[0];
          totalBytes -= outPreviewValueBytes(cache[oldest]);
          delete cache[oldest];
          keys = keys.slice(1);
        }
      // eslint-disable-next-line react-hooks/exhaustive-deps -- MAX_OUT_PREVIEW_CACHE*/outPreviewValueBytes are render-invariant; listing them would churn the callback identity every render
      }, []);
      const outPreviewQueue = useRef({ active: 0, jobs: [] });
      const runQueuedPreview = useCallback((/** @type {() => Promise<OutputPreview>} */ job) => /** @type {Promise<OutputPreview>} */ (new Promise((resolve, reject) => {
        const q = outPreviewQueue.current;
        const pump = () => {
          while (q.active < 2 && q.jobs.length > 0) {
            const item = q.jobs.shift();
            if (!item) break;
            q.active += 1;
            Promise.resolve()
              .then(item.job)
              .then(item.resolve, item.reject)
              .finally(() => {
                q.active -= 1;
                setTimeout(pump, 60);
              });
          }
        };
        q.jobs.push({ job, resolve, reject });
        pump();
      })), []);
      const outputListSig = (list) => (list || []).map((o) => `${o.path || ''}|${o.mtime || 0}|${o.size || 0}|${o.sessionId || ''}|${o.source || ''}|${o.name || ''}`).join('\n');
      const outputsSigRef = useRef(outputListSig(kbCache.outputs));
      const outputsSkippedSigRef = useRef((kbCache.outputsSkipped || []).join('\n'));
      const OUTPUT_CATS = [
        { key: 'all', label: t.kbOutCatAll, color: '#6a6a78', icon: GridIcon },
        { key: 'web', label: t.kbOutCatWeb, color: '#2f6beb', icon: AppWindow },
        { key: 'doc', label: t.kbOutCatDoc, color: '#2b9d7a', icon: FileText },
        { key: 'img', label: t.kbOutCatImg, color: '#d6589a', icon: ImageIcon },
        { key: 'ppt', label: t.kbOutCatPpt, color: '#e0773a', icon: PresentationIcon },
      ];
      const outCatMeta = (k) => OUTPUT_CATS.find((c) => c.key === k) || OUTPUT_CATS[0];
      const outputsDisposedRef = useRef(false);
      const refreshOutputs = useCallback(async () => {
        const res = bridge && bridge.artifacts.listDeliverableIndex
          ? await bridge.artifacts.listDeliverableIndex().catch(() => null)
          // Fallback for a bridge without the facade: v2 carries this
          // dist's expected {rows, skipped} shape (the facade owns the
          // legacy-array negotiation for older desktops).
          : await invokeTauri('list_deliverable_index_v2').catch(() => null);
        // Unmount cleanup already released the big table: an in-flight
        // request started before unmount must not write the index back into
        // the module-level cache once it resolves, or it would undo the
        // cleanup (setOutputs after unmount is a no-op and harmless).
        if (outputsDisposedRef.current) return;
        // null = the refresh REJECTED (sessions root unreadable, transport
        // down): a total failure must not read as a clean bill (round-7
        // review P2). The rejected refresh re-lists the retained cache below
        // (the sig compare then no-ops, keeping the last successful table)
        // and raises the scan-error banner with a retry action instead of
        // silently degrading to an empty/partial list.
        const scanFailed = !res;
        // The command returns { rows, skipped }: rows are the listable
        // deliverables, skipped names the session records the scan could not
        // read — the "incomplete ≠ empty" disclosure the panel renders.
        const nextList = scanFailed ? kbCache.outputs : (res && Array.isArray(res.rows) ? res.rows : []);
        const nextSkipped = scanFailed ? kbCache.outputsSkipped : (res && Array.isArray(res.skipped) ? res.skipped : []);
        const nextSig = outputListSig(nextList);
        if (nextSig !== outputsSigRef.current) {
          outputsSigRef.current = nextSig;
          setOutputs(nextList);
          kbCache.outputs = nextList;
        }
        const nextSkippedSig = nextSkipped.join('\n');
        if (nextSkippedSig !== outputsSkippedSigRef.current) {
          outputsSkippedSigRef.current = nextSkippedSig;
          setOutputsSkipped(nextSkipped);
          kbCache.outputsSkipped = nextSkipped;
        }
        setOutputsScanError(scanFailed);
        setOutputsLoaded(true);
        kbCache.outputsLoaded = true;
      }, []);
      useEffect(() => { if (sub === 'output') refreshOutputs(); }, [sub, refreshOutputs]);
      useEffect(() => {
        if (sub !== 'output') return;
        const onFocus = () => refreshOutputs();
        window.addEventListener('focus', onFocus);
        return () => window.removeEventListener('focus', onFocus);
      }, [sub, refreshOutputs]);
      const outputArtifactKey = ((bs && bs.artifacts) || []).map((a) => `${a.path || ''}:${a.basename || ''}`).join('|');
      useEffect(() => {
        if (sub === 'output') refreshOutputs();
      }, [sub, outputArtifactKey, refreshOutputs]);
      // The view renders conditionally on demand and module-level caches
      // survive the whole window lifetime after unmount: the deliverables
      // index is an unbounded table, released on unmount; lightweight fields
      // (stats/embedInfo/scan cursors etc.) are kept. A remount re-fetches
      // via the existing sub='output' refreshOutputs() path; resetting
      // outputsLoaded hands control to the skeleton and avoids flashing the
      // "empty state". The disposed flag blocks late writebacks.
      useEffect(() => () => {
        outputsDisposedRef.current = true;
        kbCache.outputs = [];
        kbCache.outputsLoaded = false;
        kbCache.outputsSkipped = [];
      }, []);
      const filteredOutputs = React.useMemo(() => {
        const q = outQuery.trim().toLowerCase();
        return outputs.filter((o) => {
          const catOk = outCat === 'all' || o.category === outCat;
          const qOk = !q || String(o.name || '').toLowerCase().includes(q) || String(o.source || '').toLowerCase().includes(q);
          return catOk && qOk;
        });
      }, [outputs, outCat, outQuery]);
      const sortedFilteredOutputs = React.useMemo(() => sortByTimeDesc(filteredOutputs, outSortDir), [filteredOutputs, outSortDir]);
      const queryOutputs = React.useMemo(() => {
        const q = outQuery.trim().toLowerCase();
        return outputs.filter((o) => !q || String(o.name || '').toLowerCase().includes(q) || String(o.source || '').toLowerCase().includes(q));
      }, [outputs, outQuery]);
      const outputCount = (k) => k === 'all' ? outputs.length : outputs.filter((o) => o.category === k).length;
      const groupOutputs = (list) => {
        const now = new Date();
        const startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() / 1000;
        const startWeek = startToday - ((now.getDay() + 6) % 7) * 86400;
        const groups = [
          { key: 'today', label: t.kbOutGroupToday, ts: startToday, rows: [] },
          { key: 'week', label: t.kbOutGroupWeek, ts: startWeek, rows: [] },
        ];
        const byMonth = new Map();
        list.forEach((o) => {
          const mtime = o.mtime || 0;
          if (mtime >= startToday) { groups[0].rows.push(o); return; }
          if (mtime >= startWeek) { groups[1].rows.push(o); return; }
          const d = o.mtime ? new Date(o.mtime * 1000) : null;
          const key = d ? `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}` : 'unknown';
          if (!byMonth.has(key)) {
            byMonth.set(key, {
              key,
              label: d ? t.kbOutMonthLabel(d.getFullYear(), d.getMonth() + 1) : t.kbOutGroupUnknown,
              ts: d ? new Date(d.getFullYear(), d.getMonth(), 1).getTime() : 0,
              rows: [],
            });
          }
          const monthRows = byMonth.get(key).rows;
          monthRows[monthRows.length] = o;
        });
        for (const g of byMonth.values()) groups.push(g);
        return groups.filter((g) => g.rows.length > 0);
      };
      const openOutputChat = async (o) => {
        if (bridge && bridge.sessions.switchToSession && o.sessionId) {
          await bridge.sessions.switchToSession(o.sessionId);
        }
      };
      const continueOutput = async (o) => {
        await openOutputChat(o);
        if (bridge && bridge.chat.prefillComposer) {
          bridge.chat.prefillComposer(`${t.kbOutContinuePrefill(o.name)}\n\n${t.uiKnowledge.filePathLabel}${o.path}\n\n${t.kbOutRequirementLabel}`);
        }
      };
      const newOutputProject = async (o) => {
        if (bridge && bridge.sessions.createNewSession) await bridge.sessions.createNewSession();
        if (bridge && bridge.chat.prefillComposer) {
          bridge.chat.prefillComposer(`${t.kbOutContinuePrefill(o.name)}\n\n${t.uiKnowledge.filePathLabel}${o.path}\n\n${t.kbOutRequirementLabel}`);
        }
      };

      // ================= 文件管理 (L0) =================
      const [scan, setScan] = useState(kbCache.scan);
      const [stats, setStats] = useState(kbCache.stats);
      const [types, setTypes] = useState(kbCache.types);
      const [loaded, setLoaded] = useState(kbCache.loaded); // L0 首次拉完才 true,之前不判空状态
      const [cat, setCat] = useState('all');
      const [query, setQuery] = useState('');
      const [results, setResults] = useState([]);
      const [searched, setSearched] = useState(false);
      const [fileSortDir, setFileSortDir] = useState('desc');
      const [addToKb, setAddToKb] = useState(null);

      const CATS = [
        { key: 'all', label: t.kbCatAll, exts: null },
        { key: 'doc', label: t.kbCatDoc, exts: ['doc','docx','md','txt','rtf','odt','wps','html','htm','mhtml','mht'] },
        { key: 'sheet', label: t.kbCatSheet, exts: ['xls','xlsx','csv','ods','et'] },
        { key: 'ppt', label: t.kbCatPpt, exts: ['ppt','pptx','odp','dps'] },
        { key: 'pdf', label: t.kbCatPdf, exts: ['pdf'] },
        { key: 'img', label: t.kbCatImg, exts: ['png','jpg','jpeg','gif','webp','bmp','svg','heic'] },
        { key: 'zip', label: t.kbCatZip, exts: ['zip','rar','7z','tar','gz'] },
      ];
      const extCountMap = React.useMemo(() => { const m = {}; types.forEach((x) => { m[x.ext] = x.count; }); return m; }, [types]);
      const catCount = (c) => {
        if (!c.exts) return stats ? stats.totalFiles : 0;
        return c.exts.reduce((s, e) => s + (extCountMap[e] || 0), 0);
      };
      const sortedResults = React.useMemo(() => sortByTimeDesc(results, fileSortDir), [results, fileSortDir]);

      const refreshL0 = useCallback(async () => {
        // 三个查询并行(原顺序 await 累加延迟);拉完更新缓存 + loaded,供 remount 秒显。
        const [s, st, ty] = await Promise.all([
          invokeTauri('kb_scan_status').catch(() => null),
          invokeTauri('kb_stats').catch(() => null),
          invokeTauri('kb_type_counts').catch(() => []),
        ]);
        if (s) setScan(s);
        if (st) setStats(st);
        setTypes(ty || []);
        kbCache.scan = s || kbCache.scan;
        kbCache.stats = st || kbCache.stats;
        kbCache.types = ty || kbCache.types;
        kbCache.loaded = true;
        setLoaded(true);
      }, []);
      useEffect(() => {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronous setState in this effect is intentional: mirrors into local state right after reading the backend snapshot, avoiding first-frame flicker
        if (!outputsOnly) refreshL0();
      }, [outputsOnly, refreshL0]);
      useEffect(() => {
        if (outputsOnly || !scan || !scan.running) return;
        // 扫描中:既刷统计(类型卡数字增长),也增量重查文件表——文件随扫描逐渐冒出来,
        // 不再"顶部扫描中却下面说没有文件"。cat/query 进依赖,让闭包取当前筛选/搜索值。
      // eslint-disable-next-line react-hooks/immutability -- pre-declaration access is a same-module function reference, already initialized at runtime
        const id = setInterval(() => { refreshL0(); runSearch(cat, query); }, 1500);
        return () => clearInterval(id);
      // eslint-disable-next-line react-hooks/exhaustive-deps -- dependency list manually reviewed: this effect only needs the listed deps; completing it would cause duplicate requests or polling loops
      }, [outputsOnly, scan ? scan.running : false, cat, query]);

      // 文件表分页:首页 limit=200,超出部分走后端已有的 (mtime, id) keyset
      // 游标(store.rs search 的 ORDER BY f.mtime DESC, f.id DESC 全序契约)
      // 以 mtimeBefore+idBefore 续页。「加载更多」逐页追加,扫表不再静默截断在前
      // 200 行;截断期间展示「仅显示前 N 个文件」提示。扫描中轮询会整表重查,
      // 加载更多仅在非扫描态出现。
      const searchCursorOf = (page) => (page.length
        ? { mtime: page[page.length - 1].mtime, id: page[page.length - 1].id }
        : null);
      const [searchPaging, setSearchPaging] = useState({ gen: 0, cursor: null, hasMore: false, loading: false, query: null });
      const searchGenerationRef = useRef(0);
      // 续页追加去重:offset/keyset 分页在表并发变动时(扫描新增、导入插入)可能
      // 送回已展示过的行;按行的稳定键去重,重复 key 不再进渲染列表。已见集合每
      // 次追加线性扫一遍 prev,页大小固定,成本可忽略。
      const dedupeAppendBy = (prev, page, keyOf) => {
        if (!page.length) return prev;
        const seen = new Set(prev.map(keyOf));
        const fresh = page.filter((row) => !seen.has(keyOf(row)));
        return [...prev, ...fresh];
      };
      const buildSearchQuery = (catKey, text, cursor) => {
        const c = CATS.find((x) => x.key === catKey) || CATS[0];
        const q = { text: text || null, limit: KB_SEARCH_PAGE_SIZE };
        if (c.exts) q.exts = c.exts;
        if (cursor) { q.mtimeBefore = cursor.mtime; q.idBefore = cursor.id; }
        return q;
      };
      const runSearch = async (catKey, text) => {
        // 代际守卫:扫描轮询每 1.5s 整表重查,进行中的「加载更多」若在重查之后
        // 才落地,会把旧筛选的续页追加到新首页之后(旧 path 作 key 还会撞 React
        // 重复键)。runSearch 先自增代际,续页落地前校验,被取代即整体丢弃。
        const generation = ++searchGenerationRef.current;
        try {
          const req = buildSearchQuery(catKey, text);
          const page = await invokeTauri('kb_search', { query: req }) || [];
          if (generation !== searchGenerationRef.current) return;
          setResults(page);
          // 游标连同产生它的首屏请求(text/exts/limit)一起钉进分页状态:「加载
          // 更多」用钉住的请求拼游标续查,不读输入框里的实时文本——否则改了
          // 搜索词再点续页,会用新词配旧游标、把另一轮筛选的续页接进旧结果
          // (r4 review;与 gen 锚定同一血缘)。
          setSearchPaging({ gen: generation, cursor: searchCursorOf(page), hasMore: page.length >= KB_SEARCH_PAGE_SIZE, loading: false, query: req });
        }
        catch {
          if (generation !== searchGenerationRef.current) return;
          setResults([]);
          setSearchPaging({ gen: generation, cursor: null, hasMore: false, loading: false, query: null });
        }
        if (generation === searchGenerationRef.current) setSearched(true);
      };
      const loadMoreSearch = async () => {
        if (!searchPaging.cursor || !searchPaging.query || searchPaging.loading) return;
        // 续页合法性锚定在产生这页游标的那次重置(searchPaging.gen),不是点击时刻
        // 的最新代际:重置在途时旧 footer 仍可见,点击会拿旧 cursor 配新筛选发一条
        // 注定作废的请求——旧代际在落地时必被代际校验丢弃,这里在点击时就直接拒发。
        if (searchPaging.gen !== searchGenerationRef.current) return;
        const generation = searchPaging.gen;
        setSearchPaging((p) => ({ ...p, loading: true }));
        try {
          // 用产生游标的那次搜索钉住的请求(text/exts)拼游标,不读实时输入框
          // 文本(理由见 runSearch 的钉注)。
          const page = await invokeTauri('kb_search', { query: { ...searchPaging.query, mtimeBefore: searchPaging.cursor.mtime, idBefore: searchPaging.cursor.id } }) || [];
          if (generation !== searchGenerationRef.current) return;
          setResults((prev) => dedupeAppendBy(prev, page, (row) => row.path));
          // 续页成功后必须把钉住的请求(query)带进新状态:守卫要求 searchPaging.query
          // 存在,漏写会让第二次「加载更多」起全部静默拒绝(r5 review)。
          setSearchPaging({ gen: generation, cursor: searchCursorOf(page) || searchPaging.cursor, hasMore: page.length >= KB_SEARCH_PAGE_SIZE, loading: false, query: searchPaging.query });
        } catch {
          if (generation === searchGenerationRef.current) setSearchPaging((p) => ({ ...p, loading: false }));
        }
      };
      // eslint-disable-next-line react-hooks/exhaustive-deps -- dependency list manually reviewed: this effect only needs the listed deps; completing it would cause duplicate requests or polling loops
      useEffect(() => { if (sub === 'files') runSearch(cat, query); }, [cat, sub]);

      const startScan = async () => { try { setScan(await invokeTauri('kb_start_scan', { roots: null })); } catch { /* silently degrade */ } };
      useEffect(() => {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronous setState in this effect is intentional: mirrors into local state right after reading the backend snapshot, avoiding first-frame flicker
        if (!outputsOnly && scan && !scan.running && scan.phase === 'done') { refreshL0(); runSearch(cat, query); }
      // eslint-disable-next-line react-hooks/exhaustive-deps -- dependency list manually reviewed: this effect only needs the listed deps; completing it would cause duplicate requests or polling loops
      }, [outputsOnly, scan ? scan.running : false]);

      const scanning = !!(scan && scan.running);
      const total = stats ? stats.totalFiles : 0;
      // 加 loaded:首次拉完前不判"还没建立索引"(避免把"加载中"误显示成空状态)。
      const neverScanned = loaded && !scanning && total === 0;

      // 懒触发增量扫:进入文件管理页时,库非空且距上次扫描超冷却期才扫一次(先用缓存秒显、
      // 扫完刷新)。不进页=零扫描;库空(新用户)走空状态手动首扫,不在这里自动全盘扫。
      // 全盘索引可能覆盖数十万文件，5 分钟冷却会让用户频繁切页时反复触发重 I/O。
      // 自动刷新降为 6 小时一次；需要立即同步时仍可点页面里的手动扫描。
      const AUTOSCAN_COOLDOWN = 6 * 60 * 60;
      useEffect(() => {
        if (sub !== 'files' || !loaded || scanning || total === 0) return;
        const last = scan && scan.finishedAt ? scan.finishedAt : 0;
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronous setState in this effect is intentional: mirrors into local state right after reading the backend snapshot, avoiding first-frame flicker
        if (Math.floor(Date.now() / 1000) - last > AUTOSCAN_COOLDOWN) startScan();
      // eslint-disable-next-line react-hooks/exhaustive-deps -- dependency list manually reviewed: this effect only needs the listed deps; completing it would cause duplicate requests or polling loops
      }, [loaded, sub]);

      // ================= 知识库 (L1) =================
      const [colls, setColls] = useState(kbCache.colls);
      const [activeColl, setActiveColl] = useState(null);
      const activeCollRef = useRef(activeColl);
      useEffect(() => { activeCollRef.current = activeColl; }, [activeColl]);
      const [docs, setDocs] = useState([]);
      const [allDocs, setAllDocs] = useState(kbCache.allDocs);
      // kb_documents 分页状态(offset 续页):hasMore 以「整页返回」推断,
      // hasMore=false 表示后面没有更多页。刷新路径(loadDocs/loadColls)重置回第 0 页。
      const [docsPaging, setDocsPaging] = useState({ gen: 0, collId: null, offset: 0, hasMore: false, loading: false });
      // 选中集刷新失败的可见错误态(review P2):失败收起 hasMore 后 footer
      // 会返回 null,残留行看似"已耗尽"——置位后 footer 渲染不完整提示 +
      // 首页重试入口;新尝试/成功即清除。
      const [docsLoadError, setDocsLoadError] = useState(false);
      // 跨库总表(All Documents)刷新失败的可见错误态(review P2 round-34,
      // 与 docsLoadError 同族):removeDocument 成功后的链式 loadColls 失败
      // 会收起 allDocsPaging.hasMore 且保留残留行——两个重试渲染都要求
      // activeColl,总表泳道永远到不了错误提示/首页重试。置位后空态分支
      // 与 footer 都渲染不完整提示 + loadColls 首页重试;新尝试/成功即清除。
      const [allDocsLoadError, setAllDocsLoadError] = useState(false);
      // Which collection's rows `docs` actually HOLDS (review P2, loaded
      // identity distinct from the in-flight stamp): updated only when a
      // reset page lands. The entry stamp alone could not gate the render —
      // stamping B while `docs` still holds A admitted A's rows under B's
      // heading, and a rejected B request left them there indefinitely.
      const [docsLoadedCollId, setDocsLoadedCollId] = useState(null);
      const [allDocsPaging, setAllDocsPaging] = useState({ gen: 0, offset: 0, hasMore: false, loading: false });
      const [idx, setIdx] = useState(null);
      const [importError, setImportError] = useState('');
      const [failedFilesLoading, setFailedFilesLoading] = useState(false);
      const failedPaginationRef = useRef({ jobId: null, generation: 0, initialized: false, nextOffset: 0 });
      const replaceIndexState = useCallback((next) => {
        const generation = failedPaginationRef.current.generation + 1;
        failedPaginationRef.current = {
          jobId: next && next.jobId ? next.jobId : null,
          generation,
          initialized: false,
          nextOffset: 0,
        };
        setFailedFilesLoading(false);
        setIdx(next);
      }, []);
      const invalidateFailedPagination = useCallback(() => {
        const current = failedPaginationRef.current;
        failedPaginationRef.current = {
          jobId: current.jobId,
          generation: current.generation + 1,
          initialized: false,
          nextOffset: 0,
        };
        setFailedFilesLoading(false);
      }, []);
      const [newColl, setNewColl] = useState(null);
      const [delColl, setDelColl] = useState(null); // 待删除知识集(二次确认),null=无
      const [confirmDoc, setConfirmDoc] = useState(null); // 待从知识库移除的文档,null=无
      const [removeDocError, setRemoveDocError] = useState('');
      const [embedInfo, setEmbedInfo] = useState(kbCache.embedInfo);
      const [kbModel, setKbModel] = useState(kbCache.model); // embedding 模型部署状态(null=未知)
      const [kbCat, setKbCat] = useState('all'); // 知识库分类筛选 tab

      // 集内文档表代际守卫:切集/失败重载会重置整表(openColl→loadDocs),进行中的
      // 「加载更多」若在重置后才落地,会把旧集的续页追加到新集的首页之后,还会用
      // 旧集的 offset 覆盖 docsPaging(下一次续页就翻错集了)。整表重载先自增代际,
      // 续页落地前校验,被取代即整体丢弃(与 failedPaginationRef 同一模式)。
      // 续页的代际取自产生这页 offset 的那次重置(docsPaging.gen),不是点击时刻的
      // 最新代际:重置在途时旧 footer 仍可见,点击会拿旧 offset 配新集发一条注定
      // 作废的请求——旧 offset 在落地时必被代际校验整体丢弃。注意与 search
      // 表不同:loadDocs 在进入时即盖章新代际,重置在途时点击侧两侧代际相等、
      // 点击时代际检查放行——此处的拦截面是 collId 身份检查与落地校验,
      // 两者都过时落地的也是连贯状态(kb_docs_paging_stamp 钉住该形状)。
      // 代际之外还要盖章「这是哪个集的 offset」(docsPaging.collId):轮询曾以
      // 闭包旧集触发的重置落地后,它本身就是最新代际,代际守卫拦不住跨集续页
      // (r15 review)——身份不配在点击时直接拒发。
      const docsGenerationRef = useRef(0);
      const allDocsGenerationRef = useRef(0);
      const loadDocs = async (cid) => {
        const generation = ++docsGenerationRef.current;
        // Stamp the in-flight target at entry (review P2, stale rows under a
        // new heading): openColl flips the heading and starts the load in the
        // same event, so React batches this stamp into the same commit — a
        // FAILED switch can then no longer leave the previous collection's
        // rows (with live delete actions) rendering under the new heading;
        // the render gate below holds the table empty until THIS
        // collection's page lands. Same-collection refresh failures keep the
        // stamp matching, so their rows survive.
        // `loading: true` rides in the SAME stamp (review P2, paging race):
        // the spread keeps the previous offset (say 400) while upgrading the
        // generation, so a same-collection refresh previously left a window
        // where every load-more guard passed — gen equal, collId equal,
        // loading false — and the click fired offset 400 under the NEW
        // generation. If the replacement page landed first, the continuation
        // was no longer stale for any guard: it appended 400.. onto the
        // fresh 200, hiding rows 200..400 while hasMore eventually collapsed
        // with them undisplayed. Marking the refresh in-flight invalidates
        // the footer for the whole window; the replacement page publishes
        // the real next offset when it lands.
        setDocsPaging((p) => ({ ...p, gen: generation, collId: cid, loading: true }));
        // A new attempt clears the previous refresh's error banner (review
        // P2: the failed-refresh retry path below re-enters through here).
        setDocsLoadError(false);
        try {
          const page = await invokeTauri('kb_documents', { collectionId: cid, limit: KB_DOCS_PAGE_SIZE, offset: 0 }) || [];
          if (generation !== docsGenerationRef.current) return;
          setDocs(page);
          // The loaded identity moves ONLY with landed rows: a failed switch
          // leaves it on the old collection, so the render gate keeps the
          // table empty under the new heading (the old rows are never
          // mis-owned); a same-collection refresh keeps it matching and the
          // rows survive.
          setDocsLoadedCollId(cid);
          setDocsPaging({ gen: generation, collId: cid, offset: page.length, hasMore: page.length >= KB_DOCS_PAGE_SIZE, loading: false });
        } catch {
          // 整表重置失败:清掉在途「加载更多」的 loading(其响应会因代际失配被
          // 丢弃、不会自己清),否则旧分页的按钮永远转圈;并把 hasMore 一并收起
          // ——旧分页属于被取代的上一轮,续页点击必被代际校验拒发,死按钮只会
          // 误导(r4 review)。失败本身也要按代际校验:陈旧重置的失败落在新重置
          // 落地之后时,无守卫的收起会把新状态的 footer 拆掉,第 0 页之后的行
          // 变成不可达,直到下一次重置才自愈(r6 review)。
          // 收起 ≠ 无声(review P2):hasMore=false 让旧 offset 的续页路径保持
          // 作废,但 footer 随之返回 null,残留行会看起来"已耗尽",剩余文档
          // 在该视图里不可达(removeDocument 成功后的链式刷新失败即触发)。
          // 置错误态:footer 渲染可见的不完整提示 + 首页重试按钮(重试走
          // loadDocs 本体,代际守卫原样生效),直到下一次成功或新尝试。
          if (generation === docsGenerationRef.current) {
            setDocsPaging((p) => ({ ...p, loading: false, hasMore: false }));
            setDocsLoadError(true);
          }
        }
      };
      const loadMoreDocs = async () => {
        const cid = activeColl && activeColl.id;
        if (!cid || docsPaging.loading) return;
        if (docsPaging.gen !== docsGenerationRef.current) return;
        // r15 review: 代际守卫只证明「没有更新的重置」,证明不了「同一集」。
        // 索引完成轮询曾以闭包里的旧集调 loadDocs,那次重置落地后它就是最新
        // 代际——footer 若仍可见,点击会拿旧集的 offset 配当前集发一条请求,
        // 当前集的第 0 页就此不可达且无任何报错。续页必须带上产生 offset 的
        // 集:身份不配在点击时直接拒发,请求本身也发给盖章的集(r5 搜索续页
        // 同款修法移植到集内文档表)。
        if (docsPaging.collId !== cid) return;
        const generation = docsPaging.gen;
        const collId = docsPaging.collId;
        setDocsPaging((p) => ({ ...p, loading: true }));
        try {
          const page = await invokeTauri('kb_documents', { collectionId: collId, limit: KB_DOCS_PAGE_SIZE, offset: docsPaging.offset }) || [];
          if (generation !== docsGenerationRef.current) return;
          setDocs((prev) => dedupeAppendBy(prev, page, (row) => row.id));
          setDocsPaging({ gen: generation, collId, offset: docsPaging.offset + page.length, hasMore: page.length >= KB_DOCS_PAGE_SIZE, loading: false });
        } catch {
          if (generation === docsGenerationRef.current) setDocsPaging((p) => ({ ...p, loading: false }));
        }
      };
      // State mirror of pinnedReturningRef ("terminal receipt pinned but not
      // yet displayed" — declared before loadColls, which consumes it):
      // loadColls' useCallback must consult the pending flag to hold the
      // receipt against its global status mirror, and reading the ref inside
      // that early hook would make every later mutation of it illegal for the
      // React Compiler lint (react-hooks/immutability). The ref stays the
      // poll's internal flag; this state makes the flip visible to earlier
      // closures. See the pin declarations below.
      const [receiptPending, setReceiptPending] = useState(false);
      // Round-17 review P2: unread terminal receipts, independent of the
      // pinned-progress state above. unreadNotice mirrors kbUnreadReceipts
      // into render, so the skipped-files notice can show a held receipt even
      // while a newer import owns the pinned progress display; the lazy
      // initializer claims receipts that arrived while the whole view was
      // unmounted. unreadNoticeRef is the closure-stable ownership marker:
      // earlier callbacks (loadColls below) must check it at the point of
      // applying asynchronous global reads — the receiptPending value a
      // closure captured at creation time is stale by the time its awaits
      // settle (round-17 scenario: an in-flight loadColls replaced the
      // display with the older global state after the receipt landed).
      const [unreadNotice, setUnreadNotice] = useState(() => mergedUnreadReceipt());
      const unreadNoticeRef = useRef(unreadNotice ? unreadNotice.jobId : null);
      const clearUnreadReceipts = useCallback(() => {
        kbUnreadReceipts.clear();
        unreadNoticeRef.current = null;
        setUnreadNotice(null);
      }, []);
      const loadColls = useCallback(async () => {
        try {
          const c = await invokeTauri('kb_collection_list') || [];
          setColls(c);
          setActiveColl((current) => (current ? c.find((item) => item.id === current.id) || null : null));
          kbCache.colls = c;
        } catch { /* silently degrade */ }
        // 与 loadDocs 同序:先自增代际再发请求(此前是落地后才自增,重置在途
        // 时新旧代际相等,921 行的拒发形同虚设——r4 review)。重置在途时的
        // 「加载更多」点击随即被拒,不会拿旧 offset 配新表发注定作废的请求。
        // 代际提升到 try 外声明,catch 的代际校验才拿得到它(loadDocs 同款;
        // try 内声明的 const 在 catch 不可见,失败路径会直接 ReferenceError)。
        const generation = ++allDocsGenerationRef.current;
        // 新尝试即清除上一次的总表失败态(与 loadDocs 入口清除同口径);
        // 成功重置也会经由正常路径落回干净分页。
        setAllDocsLoadError(false);
        try {
          const d = await invokeTauri('kb_documents', { collectionId: 0, limit: KB_DOCS_PAGE_SIZE, offset: 0 }) || [];
          if (generation !== allDocsGenerationRef.current) return;
          setAllDocs(d);
          setAllDocsPaging({ gen: generation, offset: d.length, hasMore: d.length >= KB_DOCS_PAGE_SIZE, loading: false });
          kbCache.allDocs = capCachedAllDocs(d);
        } catch {
          // 整表重置失败:清掉在途「加载更多」的 loading,理由同 loadDocs;
          // hasMore 一并收起(死按钮,理由同 loadDocs 的 catch 注)。失败同受
          // 代际校验,理由同 loadDocs 的 r6 注。总表失败态置位(review P2
          // round-34):残留行此时是"不完整列表",空态分支与 footer 据此
          // 渲染不完整提示 + loadColls 首页重试。
          if (generation === allDocsGenerationRef.current) {
            setAllDocsPaging((p) => ({ ...p, loading: false, hasMore: false }));
            setAllDocsLoadError(true);
          }
        }
        try { const ei = await invokeTauri('kb_embed_info'); setEmbedInfo(ei); kbCache.embedInfo = ei; } catch { /* silently degrade */ }
        try { const m = await invokeTauri('kb_model_status'); setKbModel(m); kbCache.model = m; } catch { /* silently degrade */ }
        // Round-6 review P2: while a terminal import receipt is pinned but
        // not yet displayed (receiptPending), the global status read here
        // would override it with an older failed job before the user ever
        // sees why the reimport was refused — e.g. returning to the KB tab
        // after the job finished away from the panel (this path also runs on
        // sub switches). Skip the display mirror while pending; the pin's
        // hand-back tick re-establishes the global display afterwards.
        // Round-17 review P2: receiptPending is captured at creation time —
        // an invocation that started before the receipt landed still sees
        // false here after its awaits settle. Ownership must therefore be
        // re-checked at the point of applying against unreadNoticeRef, which
        // always carries the current pending-receipt state.
        if (!receiptPending && unreadNoticeRef.current == null) {
          try { replaceIndexState(await invokeTauri('kb_index_status')); } catch { /* silently degrade */ }
        }
      }, [replaceIndexState, receiptPending]);
      // 跨库总表「加载更多」:追加下一页并同步镜像进 kbCache(与 removeDocument
      // 的缓存写法一致),翻页后缓存始终对应当前已加载的行。loadColls 的整表重置
      // 先自增代际,重置后才落地的续页整体丢弃。
      const loadMoreAllDocs = async () => {
        if (allDocsPaging.loading) return;
        // 续页代际取自产生这页 offset 的那次重置(allDocsPaging.gen),理由同
        // loadMoreDocs:重置在途时的点击直接拒发。
        if (allDocsPaging.gen !== allDocsGenerationRef.current) return;
        const generation = allDocsPaging.gen;
        setAllDocsPaging((p) => ({ ...p, loading: true }));
        try {
          const page = await invokeTauri('kb_documents', { collectionId: 0, limit: KB_DOCS_PAGE_SIZE, offset: allDocsPaging.offset }) || [];
          if (generation !== allDocsGenerationRef.current) return;
          setAllDocs((prev) => {
            const next = dedupeAppendBy(prev, page, (row) => row.id);
            kbCache.allDocs = capCachedAllDocs(next);
            return next;
          });
          setAllDocsPaging({ gen: generation, offset: allDocsPaging.offset + page.length, hasMore: page.length >= KB_DOCS_PAGE_SIZE, loading: false });
        } catch {
          if (generation === allDocsGenerationRef.current) setAllDocsPaging((p) => ({ ...p, loading: false }));
        }
      };
      // 本地文件与本地知识库两个分区依赖本机知识集数据；远程分区自行加载服务器数据。
      // 一级「产出物」只读产出物索引，不应触发任何知识库查询。
      useEffect(() => {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronous setState in this effect is intentional: mirrors into local state right after reading the backend snapshot, avoiding first-frame flicker
        if (sub === 'files' || sub === 'kb') loadColls();
      }, [sub, loadColls]);

      const kbm = (bs && bs.kbModelSetup) || {};
      // ── embedding 模型 gate：区分磁盘文件与当前进程真实可用状态。旧后端未返回
      // ready 时保持兼容；新后端加载失败则给出重试加载和原子修复入口。
      const effectiveKbModel = kbm.status || kbModel;
      const modelInstalled = effectiveKbModel == null ? true : !!effectiveKbModel.installed;
      const modelReadyKnown = effectiveKbModel && typeof effectiveKbModel.ready === 'boolean';
      const modelLoading = !!(kbm.startupLoading || (effectiveKbModel && effectiveKbModel.loading));
      const modelReady = !modelReadyKnown || effectiveKbModel.ready === true || kbm.startupReady === true;
      // 故意延迟：模型已装但首帧门控因「本地无已入库内容且远程无连接」跳过加载。
      // 这不是失败——显示正常知识库 UI（空状态可建库/导入，导入会触发真实补载），
      // 语义检索按既有口径退化为全文（embedInfo.enabled=false 徽标已表达）。
      const modelDeferred = !!(effectiveKbModel && effectiveKbModel.deferredNoUsage);
      const modelFailed = modelInstalled && modelReadyKnown && !modelReady && !modelLoading && !modelDeferred;
      // 后端状态里权威的能力位（与命令层下载/装载闸同一来源）：false = 本设备
      // 编译期即无本地嵌入（loongarch64），模型永远无法就绪——知识库按既有的
      // 全文检索降级姿态直接可用（可建库/导入/挂载，kb_search 走 FTS，见
      // local_collection_mount_allowed），不再把整个库永久锁死在下载门后。
      // 字段缺失（旧快照/mock/能力未知）按未知处理 → 维持既有模型门。
      const platformEmbedUnsupported = !!(effectiveKbModel && effectiveKbModel.localEmbedSupported === false);
      const modelUsable = (modelInstalled && (modelReady || modelDeferred)) || platformEmbedUnsupported;
      const dlProg = kbm.progress || null;
      const downloading = !!kbm.downloading;
      // 对端（共享知识库宿主等）正在安装模型：本窗口「立即加载」此刻只会撞锁失败。
      const kbPeerDownloading = !!(effectiveKbModel && effectiveKbModel.downloading);
      const mb = (n) => Math.round((n || 0) / 1048576);
      // 进度百分比:download 阶段用真实累计字节(占 0~95%),校验/准备/完成递进到 100。
      const dlPct = (() => {
        if (!dlProg) return 0;
        if (dlProg.stage === 'download' || dlProg.stage === 'verify') return dlProg.total > 0 ? Math.min(95, Math.floor(dlProg.downloaded / dlProg.total * 95)) : 0;
        if (dlProg.stage === 'prepare') return 98;
        if (dlProg.stage === 'done') return 100;
        return 0;
      })();
      const dlStageLabel = dlProg ? dlProg.stage === 'verify' ? t.kbModelStageVerify
        : dlProg.stage === 'prepare' ? t.kbModelStagePrepare
        : dlProg.stage === 'done' ? t.kbModelStageDone
        : t.kbModelStageDownload
        : t.kbModelStageDownload;
      const startModelDownload = async (repair = false) => {
        if (!canInstallKbModel || !localEmbedSupported) return;
        try {
          const st = await bridge.knowledge.downloadKbModel(repair);
          if (st) { setKbModel(st); kbCache.model = st; }
          loadColls(); // 模型就绪后刷新语义徽标/列表
        } catch { /* silently degrade */ }
      };
      // 取消进行中的模型下载：后端在下一个数据块/校验边界生效，下载 promise 以
      // "cancelled" 拒绝后由 bridge 记为中性 cancelled 态（UI 随 downloading=false 收起）。
      const [kbCancelPending, setKbCancelPending] = useState(false);
      // 取消请求受理后禁用按钮直到 downloading 结束：取消要到下一个块/校验边界
      // 才落地（读超时上限 90s），期间按钮不应看起来仍可点。
      // eslint-disable-next-line react-hooks/set-state-in-effect -- clear the interaction flag once the flow it gates has ended
      useEffect(() => { if (!downloading) setKbCancelPending(false); }, [downloading]);
      const cancelModelDownload = async () => {
        if (!downloading || kbCancelPending) return;
        setKbCancelPending(true);
        try { await bridge.knowledge.cancelKbModel(); } catch { /* facade 永不 reject；这里只防实现退化为同步抛错 */ }
      };
      // 用户恰好在首帧后台加载期间进入知识库时，模型就绪后刷新语义状态徽标。
      useEffect(() => {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronous setState in this effect is intentional: mirrors into local state right after reading the backend snapshot, avoiding first-frame flicker
        if (!outputsOnly && kbm.startupReady) loadColls();
      }, [outputsOnly, kbm.startupReady, loadColls]);

      // Jobs started by this view's own actions (add sources / resume import /
      // single-file retry) pin the poll by ID until their terminal receipt has
      // been displayed for one tick, then hand back to the global state
      // (review P2: the global selector prefers done_with_errors/interrupted,
      // so an old failed job A would, on the tick after new job B lands with a
      // done terminal state — e.g. refusing a partial replace — override B's
      // receipt and stop the poll, leaving the refusal reason invisible; only
      // reading B's terminal receipt by ID preserves it, and A's failure panel
      // then resurfaces as usual, keeping older failures reachable). If B's
      // terminal state lands while the KB panel is unmounted (user switched
      // to Files mid-import), the receipt is held instead of handed back
      // until the panel can actually display it — the hand-back would
      // otherwise override it with A before it was ever shown (round-6
      // review P2).
      // Round-17 review P2: after a full unmount (main navigation) a held
      // receipt survives in kbUnreadReceipts and the newest started job id
      // survives in kbLastStartedJobId; re-pin on mount so the existing
      // hold/hand-back poll machinery drives the display and the post-display
      // completion refresh exactly as it does in-session. The newest started
      // job wins the pin (an older unread receipt keeps displaying via
      // unreadNotice even while a newer import owns the progress panel); the
      // returning hold applies only when the pin IS the receipt's job.
      const [pinnedJobId, setPinnedJobId] = useState(() => kbLastStartedJobId || (unreadNotice ? unreadNotice.jobId : null));
      // Round-41 review P2: the poll callback awaits several transport reads,
      // and a pinImportJob from the Files button can land while one is
      // outstanding. The closure's pinnedId and the pre-await flags are then
      // stale — this ref always carries the CURRENT pin so every await
      // resumption can re-check ownership before applying the answer.
      const pinnedJobIdRef = useRef(pinnedJobId);
      const pinnedReturningRef = useRef(pinnedJobId != null && unreadNotice != null && unreadNotice.jobId === pinnedJobId);
      const pinImportJob = useCallback((jobId) => {
        // Round-17 review P2: a previous job's terminal receipt may still be
        // unread here (held in kbUnreadReceipts while the user was on the
        // Files sub-tab or away from the view entirely). Starting another
        // import must NOT discard it: the resets below clear only the
        // pinned-progress machinery — the receipt stays in the store and the
        // unread-notice effect displays (then clears) it independently.
        if (!jobId) return;
        kbLastStartedJobId = jobId;
        // Round-36 review P2: the job stays tracked until a tick collects its
        // terminal receipt — starting the next import must not orphan this
        // one's refusal if it lands between polls.
        kbTrackedImportJobs.add(jobId);
        pinnedReturningRef.current = false;
        setReceiptPending(false);
        pinnedJobIdRef.current = jobId;
        setPinnedJobId(jobId);
      }, [setReceiptPending]);
      // Round-41 review P2: tracked jobs keep the poll alive on their own —
      // after a remount with no pin and a finished global state (an older
      // failed job outranks the finished tracked job in the global selector)
      // nothing else would schedule the sweep that still owes their receipts.
      const indexing = !!(idx && idx.running) || pinnedJobId != null || kbTrackedImportJobs.size > 0;
      // Round-36 review P2: sweep every started job that still owes its
      // terminal receipt. The pinned job is excluded when its named read is
      // about to run (that read collects it); in the returning/global phases
      // nothing is excluded — collected ids leave the set, so they are never
      // re-read or replayed. A swept receipt enters the unread store only:
      // the pinned progress display stays on the newer import, and the
      // skipped-files notice surfaces the older refusal independently.
      const collectPendingReceipts = async (excludeId) => {
        if (kbTrackedImportJobs.size === 0) return;
        for (const jobId of [...kbTrackedImportJobs]) {
          if (jobId === excludeId) continue;
          let s;
          try {
            s = await invokeTauri('kb_index_status', { jobId });
          } catch {
            // Round-41 review P2: a rejected read is not proof the job is
            // gone — a transient store error reaches here while the row
            // still exists, and dropping the id would permanently lose the
            // receipt (later ticks could never retry it, and the global
            // selector would keep surfacing an older job instead). Keep
            // tracking and retry on later ticks; a job that keeps failing
            // past the budget is treated as confirmed unreadable.
            const failures = (kbSweepReadFailures.get(jobId) || 0) + 1;
            if (failures >= KB_TRACKED_READ_FAILURE_LIMIT) {
              kbSweepReadFailures.delete(jobId);
              kbTrackedImportJobs.delete(jobId);
            } else {
              kbSweepReadFailures.set(jobId, failures);
            }
            continue;
          }
          kbSweepReadFailures.delete(jobId);
          if (!s || s.running) continue;
          if (s.jobId && s.jobId !== jobId) continue;
          // Terminal receipt collected: same store path as the pinned
          // terminal tick, and the id leaves the tracked set.
          kbTrackedImportJobs.delete(jobId);
          kbUnreadReceipts.set(jobId, s);
          const merged = mergedUnreadReceipt();
          unreadNoticeRef.current = merged ? merged.jobId : null;
          setUnreadNotice(merged);
        }
      };
      // The pin is no longer honest (unreadable job / foreign response):
      // drop it and let later ticks fall back to the global poll. The
      // tracked-set membership is decided by the caller: the error path
      // keeps the job (a rejected read is not proof of removal — round-41
      // review P2 — the sweep retries it), the foreign-response path proves
      // the named read can never answer with this job again and consumes
      // the id.
      const dropPinnedJob = (pinnedId) => {
        pinnedReturningRef.current = false;
        setReceiptPending(false);
        pinnedJobIdRef.current = null;
        setPinnedJobId(null);
        if (kbLastStartedJobId === pinnedId) kbLastStartedJobId = null;
      };
      // A terminal receipt entering the unread store: the unread-notice
      // effect (or the hand-back tick) displays and then clears it.
      const storeTerminalReceipt = (jobId, s) => {
        kbUnreadReceipts.set(jobId, s);
        kbTrackedImportJobs.delete(jobId);
        const merged = mergedUnreadReceipt();
        unreadNoticeRef.current = merged ? merged.jobId : null;
        setUnreadNotice(merged);
      };
      // The pinned phase of one poll tick: read the pinned job by ID and
      // either display its progress/terminal receipt or drop an honest pin.
      const runPinnedPhase = async (pinnedId) => {
        let s;
        let readFailed = false;
        try {
          s = await invokeTauri('kb_index_status', { jobId: pinnedId });
        } catch {
          readFailed = true;
        }
        // Round-41 review P2: ownership re-check after the named read —
        // the answer may belong to a job the pin has already moved away
        // from (C's start resolved while B's read was outstanding).
        if (pinnedJobIdRef.current !== pinnedId) {
          // A superseded terminal receipt is still stored — the unread
          // notice surfaces it independently — but it must not change the
          // new owner's progress display, returning flag, or receipt
          // hold. Running, foreign, and failed answers are dropped; the
          // sweep collects the terminal state on a later tick.
          if (!readFailed && s && !s.running && (!s.jobId || s.jobId === pinnedId)) {
            storeTerminalReceipt(pinnedId, s);
          }
          return;
        }
        if (readFailed) {
          // The pinned job is unreadable right now: drop the pin and fall
          // back to the global state on the next tick. The job STAYS in
          // the tracked set — a rejected read is not proof of removal
          // (round-41 review P2) — so the sweep keeps retrying and a
          // transient error cannot permanently lose the receipt.
          dropPinnedJob(pinnedId);
          return;
        }
        if (s.jobId && s.jobId !== pinnedId) {
          // The response is not the pinned job (the fallback layer answers
          // via the global selector): the pin semantics no longer hold.
          // Drop the pin silently (neither the display nor the pagination
          // generation moves — replaceIndexState resets the loading state
          // of an in-flight failed page), and later ticks naturally fall
          // back to the global poll. The named read proved it can never
          // answer with this job again, so the id leaves the tracked set.
          dropPinnedJob(pinnedId);
          kbTrackedImportJobs.delete(pinnedId);
          return;
        }
        replaceIndexState(s);
        if (!s.running) {
          // The terminal receipt renders on this tick, and this tick is
          // display-only: it must never trigger loadColls (its embedded
          // global-state read-back would override the receipt on the same
          // tick, a review-P2 regression); the completion refresh moves to
          // the hand-back tick, by which time the receipt has been fully
          // displayed for one tick.
          // Round-17 review P2: the receipt also moves into the
          // unread-receipt store now, so it survives a full unmount and a
          // pinImportJob reset that happen before the notice could render
          // it; the store entry is dropped only on actual display (the
          // hand-back tick below or the unread-notice effect).
          storeTerminalReceipt(pinnedId, s);
          pinnedReturningRef.current = true;
          setReceiptPending(true);
        }
      };
      // 索引进度 1s 轮询(#817 B3 起走共享的 useIntervalWhen;回调 latest-ref
      // 取最新 replaceIndexState/loadColls/loadDocs/activeColl)。
      useIntervalWhen(async () => {
        // 发起时先钉住本次轮询的集:await 会跨越用户切集,闭包捕获的
        try {
          const pinnedId = pinnedJobId;
          // Round-36 review P2: sweep started jobs that still owe a terminal
          // receipt before the pinned read. While the pinned read runs below,
          // the pinned job itself is excluded — that read collects it; in the
          // returning/global phases nothing is excluded, so nothing owed can
          // be skipped. This is what keeps a refusal observed between two
          // polls reachable when the user already confirmed the next import.
          await collectPendingReceipts(pinnedReturningRef.current ? null : pinnedId);
          // Round-41 review P2: the sweep awaited above can span the Files
          // button's pinImportJob — every decision below must re-check the
          // CURRENT owner before acting on the stale captured id; the next
          // tick re-reads under the new owner instead.
          if (pinnedJobIdRef.current !== pinnedId) return;
          if (pinnedId && !pinnedReturningRef.current) {
            await runPinnedPhase(pinnedId);
            return;
          }
          // Round-6 review P2: the terminal receipt may have landed while the
          // KB panel was unmounted (the user switched to Files while the
          // import ran), so the skipped-files notice could not display it.
          // Handing back now would let the global selector override the
          // receipt with an older failed job before the user ever saw why the
          // reimport was refused. Hold the pending receipt — no global fetch,
          // pin stays — until the panel can actually display it (this exact
          // notice's mount condition); the hand-back then runs as usual: one
          // visible tick, then the global state and the completion refresh.
          const receiptHidden = pinnedId != null && !(sub === 'kb' && modelUsable);
          if (receiptHidden) return;
          const s = await invokeTauri('kb_index_status');
          // Round-41 review P2: ownership re-check after the global read — a
          // pinImportJob that landed while it was outstanding already owns
          // the display with fresh progress; applying the stale global state
          // here would stomp it, clear a fresh unread receipt, and release
          // the NEW owner's pin on the hand-back below.
          if (pinnedJobIdRef.current !== pinnedId) return;
          replaceIndexState(s);
          if (pinnedId) {
            // Hand-back tick: the global state takes over the display, and the
            // poll gate resets as the pin is cleared. This tick runs only when
            // the notice's mount condition holds, so a still-unread receipt
            // has now been actually displayed — drop it from the store, and
            // drop the last-started marker with it so a later remount cannot
            // re-pin an already-consumed job (round-17 review P2: cleared on
            // display, never before).
            if (unreadNoticeRef.current != null) clearUnreadReceipts();
            if (kbLastStartedJobId === pinnedId) kbLastStartedJobId = null;
            pinnedReturningRef.current = false;
            setReceiptPending(false);
            pinnedJobIdRef.current = null;
            setPinnedJobId(null);
          }
          if (!s.running) {
            loadColls();
            // 复审 P2×2 的合流语义:轮询是全局任务,唯一正确的刷新目标是
            // **真实当前选中集**(落地后经 ref 读),与状态请求发起时在哪个
            // 集无关——
            // ①迟到不回写(上一轮 P2):A 的状态请求待定期间切到 B,A 的迟到
            //   「索引完成」绝不能以闭包旧集调 loadDocs(A):该请求拿到的
            //   generation 晚于 B,A 的内容会盖掉 B,页状态却属于 A。
            // ②当前集的导入完成必须补全(本轮 P2):B 导入中时切到 B,切换
            //   加载等到的只是不完整首批;最后一次状态返回若按「发起时是 A」
            //   跳过,B 将带着不完整列表迎接轮询停止(无续页按钮)。
            //   loadDocs 自身递增 generation 且只把结果写进自己的集,对真实
            //   当前集刷新恒安全。
            const currentId = activeCollRef.current?.id;
            if (currentId) loadDocs(currentId);
          }
        } catch { /* silently degrade */ }
      // Round-36 review P3: the Outputs-only mount restores an ongoing pin and
      // has no knowledge surface to display receipts on — pause the poll here;
      // the unified view's mount (the return) re-enables it and its restored
      // pin recovers any receipt that landed meanwhile.
      }, 1000, indexing && !outputsOnly);

      // Round-17 review P2: drop an unread receipt only after the skipped-files
      // notice has actually rendered it for one visible tick. This covers the
      // receipts whose pinned job is gone (another import re-pinned the poll,
      // or the receipt outlived the pin across a remount), so no store entry
      // can linger holding the notice open forever; the pinned hand-back path
      // clears the same store, and whichever runs first wins (both idempotent).
      useEffect(() => {
        if (!unreadNotice || !(sub === 'kb' && modelUsable)) return;
        const jobId = unreadNotice.jobId;
        const timer = setTimeout(() => {
          if (unreadNoticeRef.current === jobId) clearUnreadReceipts();
        }, 1000);
        return () => clearTimeout(timer);
      }, [unreadNotice, sub, modelUsable, clearUnreadReceipts]);

      const resumeImport = async () => {
        if (!idx || !idx.jobId || failedFilesLoading) return;
        invalidateFailedPagination();
        setImportError('');
        try {
          const next = await invokeTauri('kb_index_resume', { jobId: idx.jobId });
          pinImportJob(next && next.jobId);
          replaceIndexState(next);
        } catch (e) {
          setImportError(`${t.kbResumeImportFailed}: ${String((e && e.message) || e)}`);
          try { replaceIndexState(await invokeTauri('kb_index_status')); } catch { /* silently degrade */ }
        }
      };
      const cancelImport = async () => {
        if (failedFilesLoading) return;
        invalidateFailedPagination();
        setImportError('');
        try {
          await invokeTauri('kb_index_cancel');
          replaceIndexState(await invokeTauri('kb_index_status'));
          loadColls();
        } catch (e) {
          setImportError(`${t.kbCancelImportFailed}: ${String((e && e.message) || e)}`);
          try { replaceIndexState(await invokeTauri('kb_index_status')); } catch { /* silently degrade */ }
        }
      };
      const retryImportFile = async (itemId) => {
        if (!idx || !idx.jobId || failedFilesLoading) return;
        invalidateFailedPagination();
        setImportError('');
        try {
          const next = await invokeTauri('kb_index_retry_file', { jobId: idx.jobId, itemId });
          pinImportJob(next && next.jobId);
          replaceIndexState(next);
        } catch (e) {
          setImportError(`${t.kbRetryImportFailed}: ${String((e && e.message) || e)}`);
          try { replaceIndexState(await invokeTauri('kb_index_status')); } catch { /* silently degrade */ }
        }
      };
      const loadMoreFailedFiles = async () => {
        if (!idx || !idx.jobId || failedFilesLoading) return;
        setFailedFilesLoading(true);
        setImportError('');
        const pagination = failedPaginationRef.current;
        const request = {
          jobId: idx.jobId,
          generation: pagination.generation,
          initialized: pagination.initialized,
          offset: pagination.initialized ? pagination.nextOffset : 0,
        };
        if (request.jobId !== pagination.jobId || request.offset == null) {
          setFailedFilesLoading(false);
          return;
        }
        try {
          const page = await invokeTauri('kb_index_failed_files', { jobId: request.jobId, offset: request.offset, limit: 50 });
          const currentPage = failedPaginationRef.current;
          if (currentPage.jobId !== request.jobId || currentPage.generation !== request.generation) return;
          failedPaginationRef.current = {
            ...currentPage,
            initialized: true,
            nextOffset: page.nextOffset == null ? null : page.nextOffset,
          };
          setIdx((current) => {
            if (!current || current.jobId !== request.jobId) return current;
            if (!request.initialized) return { ...current, failedFiles: page.files || [] };
            const known = new Set((current.failedFiles || []).map((file) => file.itemId));
            const added = (page.files || []).filter((file) => !known.has(file.itemId));
            return { ...current, failedFiles: [...(current.failedFiles || []), ...added] };
          });
        } catch (e) {
          const currentPage = failedPaginationRef.current;
          if (currentPage.jobId === request.jobId && currentPage.generation === request.generation) {
            setImportError(`${t.kbLoadFailedFilesFailed}: ${String((e && e.message) || e)}`);
          }
        } finally {
          const currentPage = failedPaginationRef.current;
          if (currentPage.jobId === request.jobId && currentPage.generation === request.generation) {
            setFailedFilesLoading(false);
          }
        }
      };

      // newColl 带 id=编辑(改名/改分类),否则新建。编辑时透传原 description(后端 UPDATE 会覆盖该列)。
      const createColl = async () => {
        if (!newColl || !newColl.name.trim()) return;
        const name = newColl.name.trim(), category = (newColl.category || '').trim() || null;
        try {
          if (newColl.id) {
            await invokeTauri('kb_collection_update', { id: newColl.id, name, category, description: newColl.description ?? null });
            if (activeColl && activeColl.id === newColl.id) setActiveColl({ ...activeColl, name, category });
          } else {
            await invokeTauri('kb_collection_create', { name, category, description: null });
          }
        } catch { /* silently degrade */ }
        setNewColl(null); loadColls();
      };
      const deleteColl = async (id) => {
        try { await invokeTauri('kb_collection_delete', { id }); } catch { /* silently degrade */ }
        if (activeColl && activeColl.id === id) setActiveColl(null);
        loadColls();
        try { replaceIndexState(await invokeTauri('kb_index_status')); } catch { /* silently degrade */ }
      };
      const removeDocument = async (document) => {
        setConfirmDoc(null);
        setRemoveDocError('');
        setDocs((current) => current.filter((item) => item.id !== document.id));
        setAllDocs((current) => {
          const next = current.filter((item) => item.id !== document.id);
          kbCache.allDocs = capCachedAllDocs(next);
          return next;
        });
        // Optimistic collection-count update (docCount/chunkCount/totalBytes all lowered on delete, clamped >= 0) consolidated into shared.
        setColls((current) => applyDocumentDelta(current, document.collectionId, document, -1));
        try {
          await invokeTauri('kb_remove_document', { docId: document.id });
        } catch (error) {
          setRemoveDocError(`${t.kbRemoveFailed}: ${String((error && error.message) || error)}`);
          const currentCollectionId = activeCollRef.current?.id;
          await Promise.all([
            loadColls(),
            currentCollectionId ? loadDocs(currentCollectionId) : Promise.resolve(),
          ]);
          return;
        }
        if (activeCollRef.current) await loadDocs(activeCollRef.current.id);
        await loadColls();
        try { replaceIndexState(await invokeTauri('kb_index_status')); } catch { /* silently degrade */ }
      };
      // 点知识库卡片=就地聚焦该集(再点同卡/「全部」取消),下方文件表随之切换。不再跳二级详情页。
      const openColl = (c) => { if (activeColl && activeColl.id === c.id) setActiveColl(null); else { setActiveColl(c); loadDocs(c.id); } };
      // Pick files/folders to add to a collection (merges the old doAdd/dzPick): kind='files' opens the file multi-select; kind='folders' opens directory selection,
      // expanded recursively by the backend WalkDir. singleCollectionShortcut = the bottom entry on the KB page: with exactly one collection add directly; with several or none go through
      // the add-to-collection popover; otherwise collectionId is the target collection chosen by the focused-state toolbar.
      const pickAndAdd = async (kind, { collectionId, singleCollectionShortcut } = {}) => {
        if (!canPickHostFiles || indexing) return;
        const picker = bridge && bridge.files && (kind === 'folders' ? bridge.files.pickFolders : bridge.files.pickFiles);
        if (!picker) return;
        let paths;
        try { paths = await picker(); } catch { paths = []; }
        if (!paths || !paths.length) return;
        if (singleCollectionShortcut) {
          if (colls.length === 1) {
            try {
              const started = await invokeTauri('kb_collection_add_sources', { collectionId: colls[0].id, paths });
              pinImportJob(started && started.jobId);
              replaceIndexState(started);
            } catch { /* silently degrade */ }
          }
          else { setAddToKb(paths); }
          return;
        }
        try {
          const started = await invokeTauri('kb_collection_add_sources', { collectionId, paths });
          pinImportJob(started && started.jobId);
          replaceIndexState(started);
        } catch { /* silently degrade */ }
      };
      // 「+ 添加 ▾」下拉菜单：文件 / 文件夹。portal 到 body 以免被 overflow-y-auto 裁剪。
      const [addMenu, setAddMenu] = useState(null); // null | {left,top,width,src}
      const addMenuRef = useRef(null); // menu itself (ported to body): outside-close uses contains so a click inside the menu does not close it
      const openAddMenu = (src, el) => {
        const r = el.getBoundingClientRect(); const w = 188, h = 96;
        const left = Math.max(8, Math.min(r.right - w, window.innerWidth - w - 8));
        const top = (r.bottom + 6 + h > window.innerHeight) ? Math.max(8, r.top - h - 6) : Math.max(8, r.bottom + 6);
        setAddMenu({ left, top, width: w, src });
      };
      // Outside pointer (pointerdown capture + contains) / Esc (preventDefault) / resize / scroll (capture) all close uniformly,
      // via the shared hook, replacing the original hand-written listener effect.
      useOutsidePointerClose(!!addMenu, () => setAddMenu(null), [addMenuRef], { escape: true, escapeOnWindow: true, preventEscapeDefault: true, viewportClose: true });
      const chooseAdd = (kind) => { const src = addMenu && addMenu.src; setAddMenu(null); if (src === 'coll') pickAndAdd(kind, { collectionId: activeColl && activeColl.id }); else pickAndAdd(kind, { singleCollectionShortcut: true }); };
      const folderPickerAvailable = !!(bridge && bridge.files && bridge.files.pickFolders);
      const docStatusLabel = (d) => d.parseStatus === 'parsed' ? `${d.nChunks} ${t.kbBlocks}` : (d.parseStatus === 'skipped' ? t.kbSkipped : (d.parseStatus === 'pending' ? t.kbStPending : d.parseStatus));

      return (
        <div className="flex-1 flex flex-col w-full h-full relative z-10 overflow-y-auto p-4 custom-scrollbar animate-in fade-in duration-300 sm:p-6 lg:p-10">
          {/* Header */}
          <div className="w-full max-w-[1400px] mx-auto border-b border-slate-200/50 dark:border-white/10">
            <div className="flex flex-col gap-3 pb-6 lg:flex-row lg:items-center lg:justify-between">
              <div className="shrink-0">
                {outputsOnly ? (
                  <div>
                    <h1 className={`text-[20px] font-bold tracking-tight ${ink}`}>{t.outputs}</h1>
                    <p className={`text-[13px] mt-0.5 ${muted}`}>{t.kbOutSub}</p>
                  </div>
                ) : (
                  <IosSegmentedControl
                    value={sub}
                    onChange={setSub}
                    isDark={isDark}
                    segments={[
                      { key: 'files', label: t.kbSubFiles, count: total ? total.toLocaleString() : null },
                      { key: 'kb', label: t.kbSubKb, count: (modelInstalled || platformEmbedUnsupported) ? (colls.length || null) : null },
                      ...(canUseRemoteKnowledge ? [{ key: 'remote', label: t.kbSubRemote }] : []),
                    ]}
                  />
                )}
              </div>
              <div className="flex min-w-0 flex-col gap-3 lg:ml-8 lg:flex-1 lg:flex-row lg:flex-wrap lg:items-center lg:justify-end">
                {sub === 'output' ? (
                  <>
                    <IosSearchField
                      value={outQuery}
                      onChange={(e) => setOutQuery(e.target.value)}
                      placeholder={t.kbOutSearchList}
                      isDark={isDark}
                      compact
                      className="w-full min-w-0 lg:max-w-[360px] lg:flex-1"
                    />
                    <IosSegmentedControl
                      value={outView}
                      onChange={setOutView}
                      isDark={isDark}
                      compact
                      segments={[
                        { key: 'grid', label: t.kbOutGallery, Icon: GridIcon },
                        { key: 'list', label: t.kbOutList, Icon: IconList },
                      ]}
                    />
                  </>
                ) : null}
                {sub === 'files' && !neverScanned ? (
                  <>
                    <IosSearchField
                      value={loaded ? query : ''}
                      placeholder={t.kbSearchPlaceholder}
                      onChange={loaded ? (e) => setQuery(e.target.value) : () => {}}
                      onKeyDown={(e) => { if (loaded && e.key === 'Enter' && !isImeComposing(e)) runSearch(cat, query); }}
                      isDark={isDark}
                      compact
                      disabled={!loaded}
                      className="w-full min-w-0 lg:max-w-[360px] lg:flex-1"
                    />
                    <button type="button" onClick={startScan} disabled={scanning || !loaded} title={t.kbRescan}
                      className={`inline-flex h-9 shrink-0 items-center rounded-full px-4 text-[13px] font-semibold shadow-sm transition-colors whitespace-nowrap ${scanning ? 'cursor-default' : ''} bg-[#E9E9EB] text-[#1D1D1F] hover:bg-[#DADADD] disabled:hover:bg-[#E9E9EB] dark:bg-[#2C2C2E] dark:text-white dark:hover:bg-[#3A3A3C] dark:disabled:hover:bg-[#2C2C2E]`}>
                      <RefreshCw size={14} className={`mr-2 opacity-70 ${scanning ? 'animate-spin' : ''}`} />
                      {scanning ? `${t.kbScanning} ${(scan.scanned || 0).toLocaleString()}` : t.kbRescan}
                    </button>
                  </>
                ) : null}
              </div>
            </div>
          </div>

          <div className="flex-1 py-6">

            {/* ============ 文件管理 ============ */}
            {sub === 'files' && (
              <div className="max-w-[1400px] mx-auto">
                {loaded ? neverScanned ? (
                  <div className={`text-center py-20 ${muted}`}>
                    <p className="text-[15px] mb-4">{t.kbEmptyHint}</p>
                    <button type="button" onClick={startScan} className={`px-5 py-2.5 rounded-full text-[14px] font-medium ${accent}`}>{t.kbScanNow}</button>
                  </div>
                ) : (
                  <div>
                    <div>
                        <div className="mb-5 flex flex-col gap-3 md:flex-row md:items-center md:justify-between">
                          <ChipTabs items={CATS} value={cat} onChange={setCat} countOf={catCount} />
                        </div>

                        {searched && results.length === 0 ? (
                          <div className={`text-center py-16 ${muted} text-[14px]`}>{scanning ? `${t.kbScanningHint} ${(scan.scanned || 0).toLocaleString()}` : t.kbNoResults}</div>
                        ) : (
                          <div className="grid grid-cols-1">
                            <div
                              className="hidden md:grid grid-cols-[minmax(0,1fr)_100px_132px_132px] items-center gap-4 border-b pb-2 text-[12px] font-medium border-b-[rgba(198,198,200,.5)] dark:border-b-[#38383A] text-[rgba(60,60,67,.55)] dark:text-[rgba(235,235,245,.5)]"
                            >
                              <span className="text-left">{t.kbColName}</span>
                              <span className="text-right">{t.kbColSize}</span>
                              <SortableTimeHeader t={t} dir={fileSortDir} onToggle={() => setFileSortDir((v) => v === 'desc' ? 'asc' : 'desc')} />
                              <span className="text-center">{t.kbOutColActions}</span>
                            </div>
                            {sortedResults.map((f) => { const e = extOf(f); return (
                              // biome-ignore lint/a11y/useKeyWithClickEvents: list-row click is a shortcut; keyboard path handled by the in-row action buttons
                              // biome-ignore lint/a11y/noStaticElementInteractions: list-row click hot zone; not a standalone interactive control
                              <div key={f.path} onClick={() => setOutputPreview({ path: f.path, sessionId: null })}
                                className={TABLE_ROW_CLASS}>
                                  <div className="grid grid-cols-[minmax(0,1fr)_auto] md:grid-cols-[minmax(0,1fr)_100px_132px_132px] items-center gap-4">
                                  <div className="flex min-w-0 items-center gap-4">
                                    <OutputFileIcon meta={{ color: extColor(e), label: extLabel(e) }} ext={e} />
                                    <div className="min-w-0">
                                      <h2 className={`text-[14px] font-semibold tracking-tight truncate mb-0.5 ${ink}`} title={f.name}>{f.name}</h2>
                                      <p className="text-[12px] truncate text-[rgba(60,60,67,.6)] dark:text-[rgba(235,235,245,.6)]">
                                        {f.path}
                                      </p>
                                    </div>
                                  </div>
                                  <span className={`hidden md:block text-right text-[12px] ${muted}`}>{fmtSize(f.size)}</span>
                                  <span className={`hidden md:block text-[12px] font-medium tabular-nums ${muted}`}>{fmtDate(f.mtime)}</span>
                                  <div className="flex shrink-0 items-center justify-end gap-1">
                                    <button type="button" title={t.kbAddToKb} onClick={(e2) => { e2.stopPropagation(); setAddToKb(f.path); }}
                                      className={`grid h-8 w-8 place-items-center rounded-[9px] transition-colors active:opacity-70 text-[#3A3A3C] hover:bg-[#F2F2F7] dark:text-[#C7C7CC] dark:hover:bg-white/[0.08]`}>
                                      <Plus size={15} />
                                    </button>
                                      {canOpenSystemFiles && (
                                        <>
                                          <button type="button" onClick={(e2) => { e2.stopPropagation(); openFile(f.path); }}
                                            className={`h-8 rounded-[9px] px-2.5 text-[12px] font-medium whitespace-nowrap transition-colors active:opacity-70 text-[#007AFF] hover:bg-[#007AFF]/10 dark:text-[#0A84FF] dark:hover:bg-[#0A84FF]/10`}>
                                            {t.kbOpen}
                                          </button>
                                          <button type="button" title={t.kbOpenFolder} onClick={(e2) => { e2.stopPropagation(); openFolder(f.path); }}
                                            className={`grid h-8 w-8 place-items-center rounded-[9px] transition-colors active:opacity-70 text-[#3A3A3C] hover:bg-[#F2F2F7] dark:text-[#C7C7CC] dark:hover:bg-white/[0.08]`}>
                                            <FolderOpen size={15} />
                                          </button>
                                        </>
                                      )}
                                  </div>
                                  <div className="col-span-2 text-[12px] md:hidden text-[rgba(60,60,67,.55)] dark:text-[rgba(235,235,245,.5)]">
                                    {fmtSize(f.size)} · {fmtDate(f.mtime)}
                                  </div>
                                </div>
                              </div>
                            );})}
                            {(() => {
                              // 截断披露+续页:仅当上一页返回满页(可能还有更多)时出现;
                              // 扫描中轮询整表重查,续页暂停展示。全部加载完后页脚消失。
                              if (scanning || !searchPaging.hasMore || results.length === 0) return null;
                              return (
                                <div className="mt-3 flex items-center justify-center gap-3 py-1">
                                  <span className={`text-[12px] ${muted}`}>{t.kbFilesShowingFirst(results.length)}</span>
                                  <button type="button" data-testid="kb-search-load-more" disabled={searchPaging.loading}
                                    onClick={loadMoreSearch}
                                    className={`flex items-center gap-1.5 rounded-full px-4 py-1.5 text-[12px] font-medium transition-colors text-[#0B57D0] hover:bg-[#0B57D0]/[0.06] disabled:cursor-default disabled:opacity-60 dark:text-[#A8C7FA] dark:hover:bg-white/[0.06]`}>
                                    {searchPaging.loading ? <RefreshCw size={13} className="animate-spin" /> : <ChevronDown size={13} className="opacity-70" />}
                                    {t.kbLoadMore}
                                  </button>
                                </div>
                              );
                            })()}
                          </div>
                        )}
                      </div>
                  </div>
                ) : (
                  // 加载骨架:页面壳即时呈现(搜索栏+真实类型卡,数字/文件用灰条占位),数据 async 填,
                  // 避免整页空白死等 refreshL0(大库冷读时尤其明显)。loaded 后切真实数据,结构一致很平滑。
                  <div>
                    <div className={`text-[15px] font-bold mb-3 ${ink}`}>{t.kbBrowseByType}</div>
                    <div className="grid grid-cols-2 md:grid-cols-4 lg:grid-cols-7 gap-3 mb-7">
                      {CATS.map((c) => { const col = CAT_COLOR[c.key] || '#8a8a9a'; const CatI = CAT_ICON[c.key] || FileText; return (
                        <div key={c.key} className={`flex items-center gap-3 p-3 rounded-xl ${panel}`} style={panelShadow}>
                          <div className="w-9 h-9 rounded-xl grid place-items-center shrink-0" style={{ background: col + (isDark ? '33' : '1f'), color: col }}><CatI size={17} /></div> {/* isDark dynamic-value: 保留 (background 依赖运行时 col) */}
                          <div className="min-w-0">
                            <div className={`text-[13px] font-bold truncate ${ink}`}>{c.label}</div>
                            <div className={`h-3 w-10 rounded mt-1.5 animate-pulse bg-black/[0.07] dark:bg-white/10`} />
                          </div>
                        </div>
                      );})}
                    </div>
                    <div className={`text-[15px] font-bold mb-3 ${ink}`}>{t.kbAllFiles}</div>
                    <SkeletonRows panelClassName={panel} panelStyle={panelShadow} />
                  </div>
                )}
              </div>
            )}

            {/* ============ 产出物 ============ */}
            {sub === 'output' && (
              <div className="max-w-[1400px] mx-auto">
                {/* Partial-result disclosure (round-4 review): records the
                    backend index could not scan (over the 32 MiB read cap,
                    unreadable, unparseable) contribute no rows, so their
                    deliverables are missing from every branch below —
                    including the "empty" one, which must not read as a
                    clean bill. */}
                {/* Total-failure disclosure (round-7 review): a rejected
                    refresh (unreadable sessions root, transport down) must
                    not read as a clean empty index. The listing below keeps
                    the last successful result and the banner offers a
                    retry. */}
                {outputsScanError && (
                  <div className="mb-4 px-4 py-2.5 rounded-[14px] text-[13px] leading-[18px] bg-[rgba(214,69,69,.08)] text-[#9A3B3B] dark:bg-[rgba(214,69,69,.12)] dark:text-[#E08A8A] flex items-center justify-between gap-3">
                    <span>{t.kbOutScanError}</span>
                    <button type="button" onClick={() => refreshOutputs()} className={`px-3 py-1 rounded-full text-[12px] font-bold shrink-0 ${soft}`}>{t.kbOutRetry}</button>
                  </div>
                )}
                {outputsLoaded && outputsSkipped.length > 0 && (
                  <div className="mb-4 px-4 py-2.5 rounded-[14px] text-[13px] leading-[18px] bg-[rgba(224,119,58,.08)] text-[#9A5B23] dark:bg-[rgba(224,119,58,.12)] dark:text-[#E0A477]">
                    {t.kbOutSkippedNotice(outputsSkipped.length)}
                  </div>
                )}
                {outputsLoaded ? outputs.length === 0 ? (
                  <KbEmptyState muted={muted} card={card} ink={ink} title={t.kbOutEmpty} hint={t.kbOutEmptyHint} />
                ) : (() => {
                  const activeOutputs = outView === 'list' ? sortedFilteredOutputs : queryOutputs;
                  if (outView === 'grid' && activeOutputs.length === 0) return (
                    <KbEmptyState muted={muted} card={card} ink={ink} title={t.kbOutEmpty} hint={t.kbOutEmptyHint} />
                  );
                  const sections = groupOutputs(activeOutputs).filter((x) => x.rows.length > 0);
                  return (
                    <div>
                      {outView === 'list' && (
                        <div className="relative mb-5">
                          <ChipTabs items={OUTPUT_CATS} value={outCat} onChange={setOutCat} countOf={(c) => outputCount(c.key)} />
                        </div>
                      )}

                      {outView === 'grid' ? (
                        <div className="space-y-8">
                          {sections.map(({ key, label, rows }) => (
                            <div key={key}>
                              <div className="flex items-center gap-3 mb-3">
                                <span className={`text-[20px] font-extrabold ${ink}`}>{label}</span>
                                <small className={`text-[13px] font-semibold ${muted}`}>{t.kbOutGroupCount(rows.length)}</small>
                                <span className="h-px flex-1 bg-gradient-to-r from-gray-400/20 to-transparent" />
                              </div>
                              <div className="grid grid-cols-1 lg:grid-cols-2 xl:grid-cols-3 gap-[18px]">
                                {rows.map((o) => (
                                    <article key={o.path} className={`group min-h-[286px] rounded-[22px] overflow-hidden border transition-all duration-200 bg-white border-black/[0.045] hover:border-black/[0.075] dark:bg-[#1C1C1E] dark:border-white/[0.055] dark:hover:bg-[#202124] dark:hover:border-white/[0.09]`}
                                      style={isDark ? { boxShadow: '0 14px 36px rgba(0,0,0,.24)' } : { boxShadow: '0 1px 2px rgba(0,0,0,.035), 0 10px 24px rgba(0,0,0,.05)' }}>{/* isDark dynamic-value: 保留 (multi-stop boxShadow) */}
                                      <OutputLivePreview o={o} onOpen={() => setOutputPreview({ path: o.path, sessionId: o.sessionId || null })} outPreviewCache={outPreviewCache} runQueuedPreview={runQueuedPreview} rememberOutPreview={rememberOutPreview} outCatMeta={outCatMeta} />
                                      <div className="px-5 pb-4">
                                        <div className="flex items-start gap-3 pt-1">
                                          <div className={`text-[17px] leading-[23px] font-semibold flex-1 min-w-0 truncate ${ink}`} title={o.name}>{o.name}</div>
                                          <span className="h-6 min-w-[48px] px-2.5 rounded-full inline-flex items-center justify-center text-[11px] font-normal tracking-[0.02em] shrink-0 text-[#0066CC] dark:text-[#8DB7FF] bg-[rgba(0,122,255,.08)] dark:bg-[rgba(10,132,255,.10)]">{String(o.ext || '').toUpperCase().slice(0, 4)}</span>
                                        </div>
                                        <div className={`flex items-center gap-2 text-[13px] mt-2 text-[#6E6E73] dark:text-[#AEAEB2]`}><span className="whitespace-nowrap shrink-0">{fmtOutputDate(o.mtime)}</span><i className="w-1 h-1 rounded-full bg-current opacity-40 shrink-0"></i><span className="truncate">{o.source || t.kbSubOutput}</span></div>
                                        <OutputActions o={o} t={t} continueOutput={continueOutput} newOutputProject={newOutputProject} openFolder={openFolder} canOpenSystemFiles={canOpenSystemFiles} canDownloadArtifacts={canDownloadArtifacts} />
                                      </div>
                                    </article>
                                  ))}
                              </div>
                            </div>
                          ))}
                        </div>
                      ) : (
                        <div>
                          {activeOutputs.length === 0 && (
                            <KbEmptyState muted={muted} card={card} ink={ink} compact title={t.kbNoResults || t.kbOutEmpty}
                              action={<button type="button" onClick={() => { setOutCat('all'); setOutQuery(''); }} className={`px-4 py-2 rounded-full text-[13px] font-bold ${soft}`}>{t.kbOutCatAll}</button>} />
                          )}
                          {activeOutputs.length > 0 && (
                            <div className="grid grid-cols-1">
                              <div
                                className="hidden md:grid grid-cols-[minmax(0,1fr)_132px_176px] items-center gap-4 border-b pb-2 text-[12px] font-medium border-b-[rgba(198,198,200,.5)] dark:border-b-[#38383A] text-[rgba(60,60,67,.55)] dark:text-[rgba(235,235,245,.5)]"
                              >
                                <span className="text-left">{t.kbColName}</span>
                                <SortableTimeHeader t={t} dir={outSortDir} justifySelfStart onToggle={() => setOutSortDir((v) => v === 'desc' ? 'asc' : 'desc')} />
                                <div className="flex justify-end">
                                  <span className="w-[144px] text-center">{t.kbOutColActions}</span>
                                </div>
                              </div>
                              {activeOutputs.map((o) => {
                                const meta = outCatMeta(o.category);
                                return (
                                  // biome-ignore lint/a11y/useKeyWithClickEvents: list-row click is a shortcut; keyboard path handled by the in-row action buttons
                                  // biome-ignore lint/a11y/noStaticElementInteractions: list-row click hot zone; not a standalone interactive control
                                  <div key={o.path} onClick={() => setOutputPreview({ path: o.path, sessionId: o.sessionId || null })}
                                    className={TABLE_ROW_CLASS}>
                                    <div className="grid grid-cols-[minmax(0,1fr)_auto] md:grid-cols-[minmax(0,1fr)_132px_176px] items-center gap-4">
                                      <div className="flex min-w-0 items-center gap-4">
                                        <OutputFileIcon meta={meta} ext={o.ext} category={o.category} />
                                        <div className="min-w-0">
                                          <h2 className={`text-[14px] font-semibold tracking-tight truncate mb-0.5 ${ink}`} title={o.name}>{o.name}</h2>
                                          <p className="text-[12px] truncate text-[rgba(60,60,67,.6)] dark:text-[rgba(235,235,245,.6)]">
                                            {o.source || t.kbSubOutput}
                                          </p>
                                        </div>
                                      </div>
                                      <div className="hidden md:block text-[12px] font-medium tabular-nums text-[rgba(60,60,67,.62)] dark:text-[rgba(235,235,245,.62)]">
                                        {fmtOutputDate(o.mtime)}
                                      </div>
                                      <OutputActions o={o} compact small stopPropagation wrapperClassName="flex shrink-0 items-center justify-end gap-1" t={t} continueOutput={continueOutput} newOutputProject={newOutputProject} openFolder={openFolder} canOpenSystemFiles={canOpenSystemFiles} canDownloadArtifacts={canDownloadArtifacts} />
                                      <div className="col-span-2 text-[12px] md:hidden text-[rgba(60,60,67,.55)] dark:text-[rgba(235,235,245,.5)]">
                                        {fmtOutputDate(o.mtime)}
                                      </div>
                                    </div>
                                  </div>
                                );
                              })}
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })() : (
                  <SkeletonRows panelClassName={panel} panelStyle={panelShadow} icon="w-8 h-8" start={70} step={7} />
                )}
              </div>
            )}
            {outputPreview && <FilePreviewModal path={outputPreview.path} sessionId={outputPreview.sessionId} t={t} onClose={() => setOutputPreview(null)} />}

            {canUseRemoteKnowledge && sub === 'remote' && <RemoteKnowledgeView t={t} localEmbedSupported={localEmbedSupported} />}

            {/* ============ 知识库 · embedding 模型未安装/加载中/加载失败 → gate ============ */}
            {/* localEmbedSupported=false 的平台（linux/loongarch64）编译期即无本地 embedding：
                整个「下载并部署」流程不可能成功，隐藏下载入口（角标/资源卡/按钮），只留平台说明。
                web 端能力快照永远缺失，阻塞通常只是「宿主桌面端尚未安装模型」——宿主平台本身
                可能支持，所以归因到桌面端（kbEmbedWebTitle/Desc）而不是宣称平台不支持。 */}
            {sub === 'kb' && !modelUsable && (
              <div className="max-w-[560px] mx-auto text-center pt-8 pb-2">
                <div className="w-[84px] h-[84px] mx-auto rounded-[24px] grid place-items-center relative"
                  style={{ background: isDark ? 'linear-gradient(135deg,#2A2440,#1E2438)' : 'linear-gradient(135deg,#efeafe,#e3ecfb)' }}>{/* isDark dynamic-value: 保留 (linear-gradient) */}
                  <Database size={40} className="text-[#6f5cf0]" />
                  {localEmbedSupported && (
                    <span className="absolute -right-1.5 -bottom-1.5 w-[30px] h-[30px] rounded-full grid place-items-center"
                      style={{ background: 'linear-gradient(135deg,#6f5cf0,#5b6cf2)', border: `3px solid ${isDark ? '#131314' : '#fff'}`, boxShadow: '0 4px 10px rgba(108,92,231,.35)' }}>{/* isDark dynamic-value: 保留 (border 模板字符串拼色) */}
                      <Download size={14} className="text-white" />
                    </span>
                  )}
                </div>
                <h2 className={`mt-5 text-[20px] font-extrabold ${ink}`}>{localEmbedSupported ? (modelInstalled ? (modelLoading ? t.kbModelLoadingTitle : t.kbModelFailedTitle) : t.kbModelTitle) : (isWeb ? t.kbEmbedWebTitle : t.kbEmbedUnsupported)}</h2>
                {(localEmbedSupported || isWeb) && (
                  <p className={`mt-2.5 mx-auto max-w-[450px] text-[13.5px] leading-relaxed ${muted}`}>{localEmbedSupported ? (modelInstalled ? (modelLoading ? t.kbModelLoadingDesc : t.kbModelFailedDesc) : t.kbModelDesc) : t.kbEmbedWebDesc}</p>
                )}

                {localEmbedSupported && (
                <div className={`mt-5 mx-auto max-w-[480px] text-left rounded-2xl p-[18px] ${panel}`} style={panelShadow}>
                  <div className="flex items-center gap-3">
                    <div className="w-[46px] h-[46px] rounded-xl grid place-items-center shrink-0 bg-[#f0eefb] dark:bg-[#2A2440]"
                      style={{ color: '#6f5cf0' }}><Package size={23} /></div>
                    <div className="flex-1 min-w-0">
                      <div className={`text-[14.5px] font-extrabold ${ink}`}>{t.kbModelPkgName}</div>
                      <div className={`text-[12px] mt-0.5 ${muted}`}>{t.kbModelPkgSub}</div>
                    </div>
                    <span className="text-[11.5px] font-bold px-2.5 py-1 rounded-lg shrink-0 text-[#6f5cf0] bg-[#efeafe] dark:bg-[#2A2440]">{(kbModel && kbModel.version) || 'bge-m3'}</span>
                  </div>
                  <div className="flex flex-wrap gap-2 mt-3.5">
                    {[
                      t.kbModelChipDownload.replace('{n}', () => String(mb(kbModel && kbModel.sizeBytes) || 545)),
                      t.kbModelChipInstalled.replace('{n}', () => String(mb(kbModel && kbModel.installedBytes) || 560)),
                      t.kbModelChipOffline, t.kbModelChipLang,
                    ].map((c, i) => (
                      <span key={i} className={`text-[11.5px] px-2.5 py-1 rounded-lg bg-[#f4f5f8] text-[#5a5a66] dark:bg-white/5 dark:text-[#C4C7C5]`}>{c}</span>
                    ))}
                  </div>
                  <div className="mt-3.5 pt-3.5 border-t border-gray-400/15 flex flex-col gap-2.5">
                    {[t.kbModelItem1, t.kbModelItem2, t.kbModelItem3].map((it, i) => (
                      <div key={i} className={`flex items-center gap-2.5 text-[12.5px] text-[#56565f] dark:text-[#C4C7C5]`}>
                        <Check size={15} className="text-[#18a957] shrink-0" />{it}
                      </div>
                    ))}
                  </div>
                </div>
                )}

                {localEmbedSupported && (downloading || modelLoading ? (
                  <div className="mt-5 max-w-[480px] mx-auto">
                    <ModelProgressIndicator
                      downloading={downloading}
                      percent={dlPct}
                      label={modelLoading && !downloading ? t.kbModelLoading : dlStageLabel}
                      onCancel={downloading ? cancelModelDownload : undefined}
                      cancelLabel={downloading ? (kbCancelPending ? t.kbModelCancelling : t.kbModelCancelBtn) : undefined}
                      cancelPending={kbCancelPending}
                    />
                  </div>
                ) : (
                  <div className="mt-5">
                    {modelFailed ? (
                      <div className="flex items-center justify-center gap-3">
                        <button type="button" onClick={() => startModelDownload(false)} className={`px-5 py-2.5 rounded-xl text-[14px] font-bold bg-[#eceef7] text-[#3f4250] dark:bg-white/10 dark:text-white`}>{t.kbModelRetryBtn}</button>
                        <button type="button" onClick={() => startModelDownload(true)} className="px-5 py-2.5 rounded-xl text-[14px] font-bold text-white"
                          style={{ background: 'linear-gradient(135deg,#6f5cf0,#5b6cf2)', boxShadow: '0 6px 16px rgba(108,92,231,.32)' }}>{t.kbModelRepairBtn} →</button>
                      </div>
                    ) : (
                      <button type="button" onClick={() => startModelDownload(false)}
                        className="px-5 py-2.5 rounded-xl text-[14px] font-bold text-white"
                        style={{ background: 'linear-gradient(135deg,#6f5cf0,#5b6cf2)', boxShadow: '0 6px 16px rgba(108,92,231,.32)' }}>
                        {t.kbModelDownloadBtn} →
                      </button>
                    )}
                    <div className={`mt-3 text-[12px] ${muted}`}>{t.kbModelFoot}</div>
                    {(kbm.error || (effectiveKbModel && effectiveKbModel.error)) && <div className="mt-2 text-[12px] text-[#d63a3a] dark:text-[#ff8a80]">{kbm.error || effectiveKbModel.error}</div>}
                    {/* 中性取消提示与红色错误互斥：错误源同上行（本地或后端 status），到来即让位；
                        对端（共享宿主）正在安装时同样让位，避免「已取消」与对端安装并存误导 */}
                    {!(kbm.error || (effectiveKbModel && effectiveKbModel.error)) && !kbPeerDownloading && kbm.cancelled && <div role="status" className={`mt-2 text-[12px] ${muted}`}>{t.kbModelCancelled}</div>}
                  </div>
                ))}
              </div>
            )}

            {/* ============ 知识库 列表（模型已就绪）============ */}
            {sub === 'kb' && modelUsable && (
              <div className="max-w-[1400px] mx-auto">
                <div className={`rounded-3xl p-7 mb-6 flex items-center gap-6 bg-gradient-to-br from-[#ece8fc] to-[#dcebfb] dark:bg-gradient-to-br dark:from-[#2A2440] dark:to-[#1E2438]`}>
                  <div className="flex-1 min-w-0">
                    <h2 className={`text-[20px] font-bold mb-3 text-[#211f33] dark:text-[#E3E3E3]`}>{t.kbBannerTitle}</h2>
                    <button type="button" onClick={() => setNewColl({ name: '', category: '' })} className="px-5 py-2.5 rounded-xl text-[14px] font-bold text-white" style={{ background: 'linear-gradient(135deg,#6f5cf0,#5b6cf2)' }}>{t.kbNewColl} →</button>
                    <div className="flex gap-2 mt-4 flex-wrap">
                      {[t.kbStep1, t.kbStep2, t.kbStep3].map((s, i) => (
                        <span key={i} className={`text-[12px] px-3 py-1.5 rounded-full bg-white/70 text-[#54506b] dark:bg-white/10 dark:text-[#C4C7C5]`}><b className="text-[#6c5ce7]">{i + 1}</b> {s}</span>
                      ))}
                    </div>
                  </div>
                  <div className="hidden xl:flex gap-3 shrink-0">
                    {['#3f7bf0', '#7b5fe6', '#1aa07a', '#d6873e', '#d6589a'].map((c, i) => (
                      <div key={i} className={`w-16 h-20 rounded-2xl grid place-items-center shadow-sm bg-white/70 dark:bg-white/10`}>
                        <div className="w-9 h-9 rounded-xl grid place-items-center" style={{ background: c + '22', color: c }}><FileText size={18} /></div>
                      </div>
                    ))}
                  </div>
                </div>

                {/* 语义检索状态 */}
                <div className="flex items-center gap-2 mb-5 text-[12px]">
      {/* eslint-disable-next-line sonarjs/no-nested-template-literals -- nested templates map 1:1 to the i18n structure; flattening hurts readability */}
                  <span className={`px-3 py-1 rounded-full ${embedInfo && embedInfo.enabled ? 'bg-[#e6f6ec] text-[#18a957] dark:bg-[#13361f] dark:text-[#7DD3A8]' : `${card} ${muted}`}`}>
                    {embedInfo && embedInfo.enabled ? `${t.kbEmbedOn}（${embedInfo.model}）` : t.kbEmbedOff}
                  </span>
                </div>

                {/* 模型已安装但本进程未加载（首帧门控 deferred——崩溃中断安装后常停在
                    这一状态）。此前页面只剩上面的徽标，没有任何继续/修复入口——加载
                    动作只能靠用户自己想到「导入文件触发补载」。真实加载失败会清
                    deferred 并落 error，改走既有失败门（Retry/Repair），不进此分支。
                    canInstallKbModel=false 的平台（web）没有本地模型安装能力，不渲染；
                    localEmbedSupported=false 的平台（linux/loongarch64）无法加载本地
                    embedding，同样不渲染。正常安装路径在该平台不存在已安装态，但
                    peer/共享宿主可能留下残留模型目录（kb_tool.rs 的同款场景），此处
                    按 fail-closed 一并隐藏。 */}
                {localEmbedSupported && canInstallKbModel && modelInstalled && !modelReady && !modelLoading && !downloading && !kbPeerDownloading && (
                  <div className={`mb-5 rounded-2xl border p-4 border-[#dfe3ee] bg-[#f8f9fd] dark:border-white/10 dark:bg-white/[0.04] flex flex-wrap items-center justify-between gap-3`}>
                    <div className="min-w-0 flex-1">
                      <div className={`text-[14px] font-bold ${ink}`}>{t.kbModelNotLoadedTitle}</div>
                      <div className={`mt-1 text-[12px] ${muted}`}>{t.kbModelNotLoadedDesc}</div>
                    </div>
                    <button type="button" onClick={() => startModelDownload(false)}
                      className={`rounded-full px-4 py-2 text-[13px] font-semibold shrink-0 ${accent}`}>{t.kbModelLoadNowBtn}</button>
                  </div>
                )}
                {(downloading || modelLoading) && (
                  <div className="mb-5 max-w-[480px]">
                    <ModelProgressIndicator downloading={downloading} percent={dlPct}
                      label={modelLoading && !downloading ? t.kbModelLoading : dlStageLabel}
                      onCancel={downloading ? cancelModelDownload : undefined}
                      cancelLabel={downloading ? (kbCancelPending ? t.kbModelCancelling : t.kbModelCancelBtn) : undefined}
                      cancelPending={kbCancelPending} />
                  </div>
                )}

                {importError && (
                  <div data-testid="kb-import-error" role="alert" className="mb-3 rounded-xl border border-[#d63a3a]/30 bg-[#d63a3a]/10 px-4 py-3 text-[12px] text-[#b72f2f] dark:text-[#ff8a80]">
                    {importError}
                  </div>
                )}
                {/* Partial-index notice: warnings come from current local documents,
                    labels are filenames, and title/tail copy is localized via i18n. */}
                {idx && Array.isArray(idx.partialWarnings) && idx.partialWarnings.length > 0 && (
                  <div data-testid="kb-import-partial-warning" role="status" className="mb-3 rounded-xl border border-[#96600F]/30 bg-[#96600F]/10 px-4 py-3 text-[12px] text-[#96600F] dark:text-[#eab66f]">
                    <div className="font-semibold">{t.kbImportPartialTitle}</div>
                    {idx.partialWarnings.map((entry) => (
                      <div key={entry} className="mt-0.5 truncate" title={entry}>{entry}</div>
                    ))}
                    {typeof idx.partialWarningsMore === 'number' && idx.partialWarningsMore > 0 && (
                      <div className="mt-0.5">{t.kbImportPartialMore.replace('{count}', () => String(idx.partialWarningsMore))}</div>
                    )}
                  </div>
                )}
                {/* Skipped-with-reason notice: a refused partial-over-complete
                    reimport keeps the previous index and finishes with zero
                    failures and empty partialWarnings, so without this block
                    the refusal (and any other recorded skip reason) was
                    invisible on a finished job. Standalone from the job panel
                    below: that panel hides once running/resumable/failed are
                    all cleared, which is exactly the finished-refusal shape. */}
                {/* Round-17 review P2: an unread receipt displays even while
                    idx carries a newer import's pinned progress (the receipt
                    no longer rides the transient display state, so starting
                    another import cannot consume it). */}
                {(() => {
                  const receiptSource = unreadNotice || idx;
                  if (!receiptSource || !Array.isArray(receiptSource.skippedFiles) || receiptSource.skippedFiles.length === 0) return null;
                  return (
                    <div data-testid="kb-import-skipped-files" role="status" className="mb-3 rounded-xl border border-[#96600F]/30 bg-[#96600F]/10 px-4 py-3 text-[12px] text-[#96600F] dark:text-[#eab66f]">
                      <div className="font-semibold">{t.kbSkippedFiles}</div>
                      {receiptSource.skippedFiles.map((file) => (
                        <div key={file.itemId} className="mt-0.5">
                          <span className="truncate font-medium" title={file.path}>{file.name}</span>
                          <span className="ml-1" title={file.error}>{file.error}</span>
                        </div>
                      ))}
                      {typeof receiptSource.skippedFilesMore === 'number' && receiptSource.skippedFilesMore > 0 && (
                        <div className="mt-0.5">{t.kbImportPartialMore.replace('{count}', () => String(receiptSource.skippedFilesMore))}</div>
                      )}
                    </div>
                  );
                })()}
                {idx && (idx.running || idx.resumable || idx.failed > 0 || idx.skippedByExcluder > 0) && (
                  <div className={`mb-5 rounded-2xl border p-4 border-[#dfe3ee] bg-[#f8f9fd] dark:border-white/10 dark:bg-white/[0.04]`}>
                    <div className="flex flex-wrap items-start justify-between gap-3">
                      <div className="min-w-0">
                        <div className={`text-[14px] font-bold ${ink}`}>
                          {idx.resumable
                            ? t.kbImportInterrupted
                            : (idx.running
                              ? t.kbIndexing
                              : (idx.failed > 0 ? t.kbImportDoneWithErrors : t.kbImportDoneSkipped))}
                        </div>
                        {idx.resumable && <div className={`mt-1 text-[12px] ${muted}`}>{t.kbImportInterruptedHint}</div>}
                        <div className={`mt-2 text-[12px] ${muted}`}>
                          {t.kbImportProgress} {idx.done || 0}/{idx.total || 0}
                          {idx.failed > 0 ? ` · ${t.kbImportErrors} ${idx.failed}` : ''}
                        </div>
                        {/* r5 review: the GUI payload always carried skippedByExcluder but
                            nothing rendered it — an import whose files all got pruned by the
                            index rules (or a name-excluded root) staged zero files and the
                            panel showed nothing at all. */}
                        {idx.skippedByExcluder > 0 && (
                          <div className={`mt-1 text-[12px] ${muted}`}>{t.kbSkippedByExcluder(idx.skippedByExcluder)}</div>
                        )}
                        {idx.currentPath && (
                          <div className={`mt-1 max-w-[760px] truncate text-[12px] ${muted}`} title={idx.currentPath}>
                            {t.kbCurrentFile} {idx.currentPath}
                            {idx.currentChunksTotal > 0 ? ` · ${t.kbChunkProgress} ${idx.currentChunksDone}/${idx.currentChunksTotal}` : ''}
                          </div>
                        )}
                      </div>
                      <div className="flex shrink-0 items-center gap-2">
                        {idx.resumable && (
                          <button type="button" onClick={resumeImport} disabled={failedFilesLoading}
                            className={`rounded-full px-4 py-2 text-[13px] font-semibold ${accent} ${failedFilesLoading ? 'cursor-default opacity-50' : ''}`}>{t.kbResumeImport}</button>
                        )}
                        {(idx.running || idx.resumable) && (
                          <button type="button" onClick={cancelImport} disabled={failedFilesLoading}
                            className={`rounded-full px-4 py-2 text-[13px] ${card} ${muted} ${failedFilesLoading ? 'cursor-default opacity-50' : ''}`}>{t.kbCancelImport}</button>
                        )}
                      </div>
                    </div>
                    {idx.failedFiles && idx.failedFiles.length > 0 && (
                      <div className="mt-4 border-t border-gray-400/15 pt-3">
                        <div className={`mb-2 text-[12px] font-semibold ${ink}`}>{t.kbFailedFiles}</div>
                        <div className="flex flex-col gap-2">
                          {idx.failedFiles.map((file) => (
                            <div key={file.itemId} className="flex items-center gap-3 text-[12px]">
                              <div className="min-w-0 flex-1">
                                <div className={`truncate font-medium ${ink}`} title={file.path}>{file.name}</div>
                                <div className="truncate text-[#d63a3a] dark:text-[#ff8a80]" title={file.error}>{file.error}</div>
                              </div>
                              <button type="button" onClick={() => retryImportFile(file.itemId)} disabled={indexing || failedFilesLoading}
                                className={`shrink-0 rounded-full px-3 py-1.5 font-medium ${soft} ${indexing || failedFilesLoading ? 'cursor-default opacity-50' : ''}`}>
                                {t.kbRetryFile}
                              </button>
                            </div>
                          ))}
                        </div>
                        {(
                          // eslint-disable-next-line react-hooks/refs -- the pagination cursor is read-only here and computed in the same frame as render; keep as-is to avoid extra state
                          (failedPaginationRef.current.jobId === idx.jobId && failedPaginationRef.current.initialized)
                          // eslint-disable-next-line react-hooks/refs -- same as above; nextOffset is read in the same frame as render
                          ? failedPaginationRef.current.nextOffset != null
                          : idx.failedFiles.length < idx.failed) && (
                          <button type="button" onClick={loadMoreFailedFiles} disabled={failedFilesLoading}
                            className={`mt-3 rounded-full px-3 py-1.5 text-[12px] font-medium ${soft} ${failedFilesLoading ? 'cursor-default opacity-50' : ''}`}>
                            {failedFilesLoading ? t.kbLoadingFailedFiles : t.kbLoadMoreFailedFiles}
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                )}

                {colls.length === 0 ? (
                  <div className={`text-center py-16 ${muted} text-[14px]`}>{t.kbNoColls}</div>
                ) : (() => {
                  const cats = ['all', ...[...new Set(colls.map((c) => c.category).filter(Boolean))]];
                  const shown = colls.filter((c) => kbCat === 'all' || c.category === kbCat);
                  return (
                  <div className="mb-8">
                    {cats.length > 1 && (
                      <div className="flex items-center gap-2 flex-wrap mb-4">
                        {cats.map((ct) => (
                          <button type="button" key={ct} onClick={() => setKbCat(ct)}
      // eslint-disable-next-line sonarjs/no-nested-template-literals -- nested templates map 1:1 to the i18n structure; flattening hurts readability
                            className={`px-4 py-1.5 rounded-full text-[13px] font-medium transition-colors ${kbCat === ct ? accent : `${card} ${muted}`}`}>
                            {ct === 'all' ? t.kbCatAll : ct}
                          </button>
                        ))}
                      </div>
                    )}
                    <div className="flex items-baseline justify-between mb-3">
                      <div className={`text-[15px] font-bold ${ink}`}>{t.kbMyColls}</div>
                      <div className={`text-[12px] ${muted}`}>{colls.length} {t.kbCollUnit} · {colls.reduce((s, c) => s + (c.docCount || 0), 0)} {t.kbDocs} · {fmtSize(colls.reduce((s, c) => s + (c.totalBytes || 0), 0))}</div>
                    </div>
                    <div className="grid grid-cols-2 md:grid-cols-3 gap-4">
                      {shown.map((c) => {
                        const prog = (idx && idx.running && idx.collectionId === c.id && idx.total > 0) ? Math.round((idx.done / idx.total) * 100) : null;
                        const isIdx = c.status === 'indexing' || prog != null;
                        return (
                        /* eslint-disable react-hooks/refs -- openColl→loadDocs touch the pagination generation refs only inside this event-callback-invoked async fn, never during render; re-enabled right after the card element */
                        // biome-ignore lint/a11y/useSemanticElements: the collection-card hot zone wraps in-card action buttons; a native <button> cannot contain them (ArtifactsPanel row precedent)
                        <div key={c.id} role="button" tabIndex={0} onClick={() => openColl(c)}
                          onKeyDown={(event) => {
                            // Enter/Space activate the card hot zone; keys and
                            // clicks bubbled from the in-card action buttons stay native.
                            if (event.target !== event.currentTarget) return;
                            if (event.key !== 'Enter' && event.key !== ' ') return;
                            event.preventDefault();
                            openColl(c);
                          }}
                          /* focus ring must be outline-based: both the active card and (light theme) every card carry an inline style.boxShadow, and an inline shadow suppresses the box-shadow-composed ring-* classes */
                          className={`p-4 rounded-2xl cursor-pointer transition-all outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#0B57D0]/60 ${panel} ${panelHover}`}
                          style={activeColl && activeColl.id === c.id ? { borderColor: collColor(c), boxShadow: `${isDark ? '' : '0 1px 2px rgba(24,24,40,.04), '}0 0 0 2px ${collColor(c)}55` } : panelShadow}>{/* isDark dynamic-value: 保留 (boxShadow 含运行时 collColor) */}
                          <div className="flex items-start gap-3">
                            <div className="w-11 h-11 rounded-xl grid place-items-center shrink-0" style={{ background: collColor(c) + (isDark ? '33' : '1f'), color: collColor(c) }}><BookOpen size={20} /></div> {/* isDark dynamic-value: 保留 (background 依赖运行时 collColor) */}
                            <div className="flex-1 min-w-0">
                              <div className={`text-[15px] font-bold truncate ${ink}`}>{c.name}</div>
                              <div className={`text-[12px] ${muted}`}>{c.category || t.kbUncat}</div>
                            </div>
                            {activeColl && activeColl.id === c.id && <Check size={18} style={{ color: collColor(c) }} className="shrink-0" />}
                          </div>
                          {c.description && <div className={`text-[12px] mt-3 line-clamp-2 ${muted}`}>{c.description}</div>}
                          {isIdx && (
                            <div className="mt-3">
                              <div className="h-1.5 rounded-full overflow-hidden bg-[#edf0fa] dark:bg-[#2A2B2D]">
                                <div className="h-full rounded-full transition-all" style={{ width: (prog == null ? 40 : prog) + '%', background: 'linear-gradient(90deg,#5b6cf2,#2f8bff)' }} />
                              </div>
                              {prog != null && <div className="text-[11px] mt-1 text-[#0B57D0] dark:text-[#A8C7FA]">{t.kbIndexing} {prog}%</div>}
                            </div>
                          )}
                          <div className="flex items-center justify-between mt-4 pt-3 border-t border-gray-400/15">
                            <span className={`text-[12px] ${muted}`}><b className="text-[#54545f] dark:text-[#C4C7C5]">{c.docCount}</b> {t.kbDocs} · {fmtSize(c.totalBytes)}</span>
                            <StatusPill s={c.status} t={t} />
                          </div>
                        </div>
                        /* eslint-enable react-hooks/refs */
                      );})}
                    </div>
                  </div>
                  );
                })()}

                {colls.length > 0 && (
                  <div>
                    {/* 知识库内文件:未选库=跨库总表(带所属列);点卡片聚焦某库=该库文件 + 加文件/删库。 */}
                    <div className="flex items-center justify-between gap-3 mb-3 min-h-[36px]">
                      <div className="flex items-center gap-2 min-w-0">
                        <div className={`text-[15px] font-bold ${ink}`}>{t.kbCollFiles}</div>
                        {activeColl && <>
                          <span className={`text-[14px] truncate ${muted}`}>· {activeColl.name}</span>
                          <button type="button" onClick={() => setActiveColl(null)} className={`shrink-0 px-2.5 py-0.5 rounded-full text-[12px] ${card} ${muted}`}>{t.kbAllColls}</button>
                        </>}
                      </div>
                      {activeColl && <div className="flex items-center gap-2 shrink-0">
                            <button type="button" onClick={(e) => { e.stopPropagation(); openAddMenu('coll', e.currentTarget); }} disabled={indexing || !canPickHostFiles} className={`flex items-center gap-2 px-4 py-2 rounded-full text-[13px] font-medium ${(indexing || !canPickHostFiles) ? 'opacity-60 cursor-default' : ''} ${soft}`}>
                          {indexing ? <RefreshCw size={14} className="animate-spin" /> : <Plus size={14} />}
                          {!indexing && <ChevronDown size={13} className="opacity-70" />}
                          {/* Round-36 review P2: the pin alone makes indexing true, and
                              after a remount with an unread receipt idx is still null —
                              show a pending label until progress actually exists. */}
                          {indexing ? (idx && typeof idx.done === 'number' && typeof idx.total === 'number' ? `${t.kbIndexing} ${idx.done}/${idx.total}` : t.kbIndexing) : t.kbAdd}
                        </button>
                        <button type="button" title={t.kbEditColl} onClick={() => setNewColl({ id: activeColl.id, name: activeColl.name, category: activeColl.category || '', description: activeColl.description ?? null })} className={`p-2 rounded-full ${iconHover}`}><Edit2 size={15} /></button>
                        <button type="button" title={t.kbDeleteColl} onClick={() => setDelColl(activeColl)} className={`p-2 rounded-full ${iconHover}`}><Trash2 size={15} /></button>
                      </div>}
                    </div>
                    {(() => {
                      // Render gate (review P2, stale rows): only the
                      // collection whose rows actually LANDED may paint under
                      // the focused heading — identity moves on success, so a
                      // failed or superseded switch shows the honest empty
                      // state and old rows are never mis-owned by the new
                      // heading (old rows survive only same-collection
                      // refreshes).
                      const rows = activeColl
                        ? (docsLoadedCollId === activeColl.id ? docs : [])
                        : allDocs;
                      if (rows.length === 0) {
                        // 空态也保留失败重试(review P2, 空态可达):空列表早退
                        // 在 footer 之前——首选失败(切换后未落地/刷新零残留)
                        // 时 docsLoadError 已置位但 rows=[],只画空态文案的话
                        // 错误提示与首页重试永远渲染不到。经 activeCollRef 取
                        // 实时选中集(r6 同口径),与 footer 重试同款按钮。
                        if (activeColl && docsLoadError) {
                          return (
                            <div className={`text-center py-12 ${muted} text-[14px]`}>
                              <div>{t.kbCollEmpty}</div>
                              <div className="mt-3 flex items-center justify-center gap-3">
                                <span className={`text-[12px] ${muted}`}>{t.kbDocsRefreshFailed}</span>
                                <button type="button" data-testid="kb-docs-retry-refresh" disabled={docsPaging.loading}
                                  onClick={() => { const id = activeCollRef.current && activeCollRef.current.id; if (id) loadDocs(id); }}
                                  className={`flex items-center gap-1.5 px-4 py-2.5 text-[12px] font-medium transition-colors text-[#0B57D0] hover:bg-[#0B57D0]/[0.06] disabled:cursor-default disabled:opacity-60 dark:text-[#A8C7FA] dark:hover:bg-white/[0.06]`}>
                                  {docsPaging.loading ? <RefreshCw size={13} className="animate-spin" /> : <ChevronDown size={13} className="opacity-70" />}
                                  {t.kbDocsRetryRefresh}
                                </button>
                              </div>
                            </div>
                          );
                        }
                        // 跨库总表泳道(review P2 round-34):未选中集时
                        // rows=allDocs——loadColls 整表重置失败置位
                        // allDocsLoadError,空总表也必须能看见失败并从首页重试
                        //(重试经 loadColls 整表重置,代际守卫不变)。
                        if (!activeColl && allDocsLoadError) {
                          return (
                            <div className={`text-center py-12 ${muted} text-[14px]`}>
                              <div>{t.kbNoCollFiles}</div>
                              <div className="mt-3 flex items-center justify-center gap-3">
                                <span className={`text-[12px] ${muted}`}>{t.kbDocsRefreshFailed}</span>
                                <button type="button" data-testid="kb-docs-retry-refresh" disabled={allDocsPaging.loading}
                                  onClick={() => loadColls()}
                                  className={`flex items-center gap-1.5 px-4 py-2.5 text-[12px] font-medium transition-colors text-[#0B57D0] hover:bg-[#0B57D0]/[0.06] disabled:cursor-default disabled:opacity-60 dark:text-[#A8C7FA] dark:hover:bg-white/[0.06]`}>
                                  {allDocsPaging.loading ? <RefreshCw size={13} className="animate-spin" /> : <ChevronDown size={13} className="opacity-70" />}
                                  {t.kbDocsRetryRefresh}
                                </button>
                              </div>
                            </div>
                          );
                        }
                        return <div className={`text-center py-12 ${muted} text-[14px]`}>{activeColl ? t.kbCollEmpty : t.kbNoCollFiles}</div>;
                      }
                      return (
                      <div className={`rounded-2xl overflow-hidden ${panel}`} style={panelShadow}>
                        <div className={`flex items-center gap-3 px-5 py-3 text-[11.5px] font-semibold ${muted} border-b border-gray-400/15 bg-[#fbfbfd] dark:bg-white/5`}>
                          <span className="flex-1 min-w-0">{t.kbColName}</span>
                          {!activeColl && <span className="w-[24%]">{t.kbColColl}</span>}
                          <span className="w-24 text-right">{t.kbStatus}</span>
                          <span className="w-16"></span>
                        </div>
                        {rows.map((d) => { const e = extOf(d); const col = extColor(e); return (
                          <div key={d.id} className={`group flex items-center gap-3 px-5 py-2.5 border-b border-gray-400/10 last:border-0 ${cardHover}`}>
                            <div className="flex-1 min-w-0 flex items-center gap-3">
                              <span className="w-7 h-7 rounded-lg grid place-items-center text-[8.5px] font-extrabold text-white shrink-0" style={{ background: col }}>{extLabel(e)}</span>
                              <span className={`text-[13px] truncate ${ink}`} title={d.name}>{d.name}</span>
                            </div>
                            {!activeColl && <span className={`w-[24%] min-w-0 flex items-center gap-2 text-[12px] ${muted}`}>
                              <span className="w-2 h-2 rounded-full shrink-0" style={{ background: collColor({ category: d.collName, name: d.collName }) }}></span>
                              <span className="truncate">{d.collName}</span>
                            </span>}
                            <span className={`w-24 text-right text-[12px] ${muted}`}>{docStatusLabel(d)}</span>
                            <div className="w-16 flex items-center justify-end gap-1 opacity-0 group-hover:opacity-100 transition-opacity">
                              {canOpenSystemFiles && <button type="button" title={t.kbOpen} onClick={() => openFile(d.path)} className={`p-1.5 rounded-full ${iconHover}`}><ExternalLink size={14} /></button>}
                              <button type="button" data-testid="kb-remove-document" title={t.kbRemove} onClick={() => setConfirmDoc(d)} className={`p-1.5 rounded-full ${iconHover}`}><Trash2 size={14} /></button>
                            </div>
                          </div>
                        );})}
                        {(() => {
                          const paging = activeColl ? docsPaging : allDocsPaging;
                          // 刷新失败的可见恢复路径(review P2):hasMore 已收起,
                          // 但残留行此时是"不完整列表"——渲染错误提示 + 首页
                          // 重试(经 activeCollRef 取实时选中集,r6 同口径),
                          // 而不是静默返回 null 让剩余文档在该视图不可达。
                          if (activeColl && docsLoadError) {
                            return (
                              <div className="flex items-center justify-center gap-3 border-t border-gray-400/10">
                                <span className={`text-[12px] ${muted}`}>{t.kbDocsRefreshFailed}</span>
                                <button type="button" data-testid="kb-docs-retry-refresh" disabled={docsPaging.loading}
                                  onClick={() => { const id = activeCollRef.current && activeCollRef.current.id; if (id) loadDocs(id); }}
                                  className={`flex items-center gap-1.5 px-4 py-2.5 text-[12px] font-medium transition-colors text-[#0B57D0] hover:bg-[#0B57D0]/[0.06] disabled:cursor-default disabled:opacity-60 dark:text-[#A8C7FA] dark:hover:bg-white/[0.06]`}>
                                  {docsPaging.loading ? <RefreshCw size={13} className="animate-spin" /> : <ChevronDown size={13} className="opacity-70" />}
                                  {t.kbDocsRetryRefresh}
                                </button>
                              </div>
                            );
                          }
                          // 跨库总表泳道(review P2 round-34):loadColls 整表
                          // 重置失败收起 hasMore 且保留残留行——总表也要有
                          // 不完整提示 + loadColls 首页重试,否则删除成功后的
                          // 链式刷新失败让残留行看似完整、Load More 消失。
                          if (!activeColl && allDocsLoadError) {
                            return (
                              <div className="flex items-center justify-center gap-3 border-t border-gray-400/10">
                                <span className={`text-[12px] ${muted}`}>{t.kbDocsRefreshFailed}</span>
                                <button type="button" data-testid="kb-docs-retry-refresh" disabled={allDocsPaging.loading}
                                  onClick={() => loadColls()}
                                  className={`flex items-center gap-1.5 px-4 py-2.5 text-[12px] font-medium transition-colors text-[#0B57D0] hover:bg-[#0B57D0]/[0.06] disabled:cursor-default disabled:opacity-60 dark:text-[#A8C7FA] dark:hover:bg-white/[0.06]`}>
                                  {allDocsPaging.loading ? <RefreshCw size={13} className="animate-spin" /> : <ChevronDown size={13} className="opacity-70" />}
                                  {t.kbDocsRetryRefresh}
                                </button>
                              </div>
                            );
                          }
                          if (!paging.hasMore) return null;
                          const shown = activeColl ? docs : allDocs;
                          return (
                            <div className="flex items-center justify-center gap-3 border-t border-gray-400/10">
                              <span className={`text-[12px] ${muted}`}>{t.kbDocsShowingFirst(shown.length)}</span>
                              <button type="button" data-testid="kb-docs-load-more" disabled={paging.loading}
                                onClick={activeColl ? loadMoreDocs : loadMoreAllDocs}
                                className={`flex items-center gap-1.5 px-4 py-2.5 text-[12px] font-medium transition-colors text-[#0B57D0] hover:bg-[#0B57D0]/[0.06] disabled:cursor-default disabled:opacity-60 dark:text-[#A8C7FA] dark:hover:bg-white/[0.06]`}>
                                {paging.loading ? <RefreshCw size={13} className="animate-spin" /> : <ChevronDown size={13} className="opacity-70" />}
                                {t.kbLoadMoreDocs}
                              </button>
                            </div>
                          );
                        })()}
                      </div>
                      );
                    })()}
                    {removeDocError && <div role="alert" className="mt-3 rounded-xl bg-[#d63a3a]/[0.08] px-3 py-2 text-[12px] text-[#b72f2f] dark:text-[#ff8a80]">{removeDocError}</div>}
                  </div>
                )}

                {/* 加入知识库入口：点击选文件/文件夹(单知识集直接加，多个弹选择) */}
                {/* biome-ignore lint/a11y/useKeyWithClickEvents: entry click is a shortcut; keyboard path handled by the toolbar add button (openAddMenu 'coll') */}
                {/* biome-ignore lint/a11y/noStaticElementInteractions: entry click hot zone; not a standalone interactive control */}
                <div onClick={(e) => { if (indexing || !canPickHostFiles) return; e.stopPropagation(); openAddMenu('dz', e.currentTarget); }} // eslint-disable-line sonarjs/no-unenclosed-multiline-block -- single-line blocks are this file's existing style; bulk re-wrapping would flood the diff
                  className={`mt-5 flex items-center justify-center gap-2 px-4 py-5 rounded-2xl border border-dashed transition-colors ${(indexing || !canPickHostFiles) ? 'cursor-default opacity-60' : 'cursor-pointer'} border-[#d4d8e2] hover:border-[#0B57D0] text-[#444746] dark:border-[#444746] dark:hover:border-[#A8C7FA] dark:text-[#C4C7C5]`}>
                  <Plus size={16} className="text-[#0B57D0] dark:text-[#A8C7FA]" />
                  <span className="text-[13px]">{t.kbAddToKb}</span>
                  {!(indexing || !canPickHostFiles) && <ChevronDown size={13} className="opacity-60" />}
                </div>
              </div>
            )}

          </div>

          {/* 删除知识集 二次确认(删库连同所有文档+索引,不可恢复) */}
          {delColl && (
            <KbDialog onClose={() => setDelColl(null)}>
              <div className={`flex items-center gap-2 text-[16px] font-bold mb-2 ${ink}`}>
                <AlertTriangle size={18} style={{ color: '#d63a3a' }} />
                {t.kbDelCollConfirm.replace('{n}', () => String(delColl.name))}
              </div>
              <div className={`text-[13px] leading-relaxed mb-5 ${muted}`}>{t.kbDelCollWarn.replace('{c}', () => String(delColl.docCount || 0))}</div>
              <div className="flex justify-end gap-2">
                <button type="button" onClick={() => setDelColl(null)} className={`px-4 py-2 rounded-full text-[13px] ${card} ${muted}`}>{t.kbCancel}</button>
                <button type="button" onClick={() => { deleteColl(delColl.id); setDelColl(null); }} className="px-4 py-2 rounded-full text-[13px] font-medium text-white" style={{ background: '#d63a3a' }}>{t.kbDelete}</button>
              </div>
            </KbDialog>
          )}

          {/* 从本地知识库移除文档：只删除索引，不触碰磁盘原文件。 */}
          {confirmDoc && (
            <KbDialog onClose={() => setConfirmDoc(null)} testId="kb-remove-document-confirm" role="dialog" ariaModal="true">
              <div className={`mb-2 flex items-center gap-2 text-[16px] font-bold ${ink}`}>
                <AlertTriangle size={18} style={{ color: '#d63a3a' }} />
                {t.kbRemoveDocConfirm.replace('{n}', () => String(confirmDoc.name))}
              </div>
              <div className={`mb-5 text-[13px] leading-relaxed ${muted}`}>{t.kbRemoveDocWarn}</div>
              <div className="flex justify-end gap-2">
                <button type="button" onClick={() => setConfirmDoc(null)} className={`rounded-full px-4 py-2 text-[13px] ${card} ${muted}`}>{t.kbCancel}</button>
                <button type="button" onClick={() => removeDocument(confirmDoc)} className="rounded-full bg-[#d63a3a] px-4 py-2 text-[13px] font-medium text-white">{t.kbRemove}</button>
              </div>
            </KbDialog>
          )}

          {/* 新建知识集 modal */}
          {newColl && (
            <KbDialog onClose={() => setNewColl(null)}>
              <div className={`text-[17px] font-bold mb-4 ${ink}`}>{newColl.id ? t.kbEditColl : t.kbNewColl}</div>
              {/* biome-ignore lint/a11y/noAutofocus: the new-collection modal focuses the name input on open; focus is the input intent */}
              <input autoFocus value={newColl.name} placeholder={t.kbCollNamePh} onChange={(e) => setNewColl({ ...newColl, name: e.target.value })} onKeyDown={(e) => { if (e.key === 'Enter' && !isImeComposing(e)) createColl(); }}
                className={`w-full px-4 py-2.5 rounded-xl mb-3 text-[14px] outline-none bg-[#F0F4F9] text-[#1F1F1F] dark:bg-[#2A2B2D] dark:text-[#E3E3E3]`} />
              <input value={newColl.category} placeholder={t.kbCollCatPh} onChange={(e) => setNewColl({ ...newColl, category: e.target.value })}
                className={`w-full px-4 py-2.5 rounded-xl mb-4 text-[14px] outline-none bg-[#F0F4F9] text-[#1F1F1F] dark:bg-[#2A2B2D] dark:text-[#E3E3E3]`} />
              <div className="flex justify-end gap-2">
                <button type="button" onClick={() => setNewColl(null)} className={`px-4 py-2 rounded-full text-[13px] ${card} ${muted}`}>{t.kbCancel}</button>
                <button type="button" onClick={createColl} className={`px-4 py-2 rounded-full text-[13px] font-medium ${accent}`}>{newColl.id ? t.kbSave : t.kbCreate}</button>
              </div>
            </KbDialog>
          )}

          {/* 加入知识库 浮层 */}
          {addToKb && (
            <KbDialog onClose={() => setAddToKb(null)} width="w-[380px]">
              <div className={`text-[16px] font-bold mb-1 ${ink}`}>{t.kbAddToKb}</div>
              <div className={`text-[12px] mb-4 truncate ${muted}`}>{Array.isArray(addToKb) ? `${addToKb.length} ${t.kbDocs}` : addToKb}</div>
              {colls.length === 0 ? (
                <div className={`text-[13px] mb-4 ${muted}`}>{t.kbNoCollsShort}</div>
              ) : (
                <div className="flex flex-col gap-1 mb-4 max-h-[240px] overflow-y-auto">
                  {colls.map((c) => (
                    <button type="button" key={c.id} onClick={async () => { try { const started = await invokeTauri('kb_collection_add_sources', { collectionId: c.id, paths: Array.isArray(addToKb) ? addToKb : [addToKb] }); pinImportJob(started && started.jobId); replaceIndexState(started); } catch { /* silently degrade */ } setAddToKb(null); setSub('kb'); }}
                      className={`text-left px-4 py-2.5 rounded-xl text-[14px] ${card} ${iconHover} ${ink}`}>{c.name}</button>
                  ))}
                </div>
              )}
              <button type="button" onClick={() => { setAddToKb(null); setSub('kb'); setNewColl({ name: '', category: '' }); }} className={`w-full px-4 py-2.5 rounded-xl text-[13px] font-medium ${soft}`}>+ {t.kbNewColl}</button>
            </KbDialog>
          )}

          {/* 「+ 添加 ▾」下拉菜单：文件 / 文件夹(后端 WalkDir 递归展开目录) */}
          {addMenu && typeof document !== 'undefined' && createPortal(
            <div ref={addMenuRef} onPointerDown={(e) => e.stopPropagation()} style={{ left: addMenu.left, top: addMenu.top, width: addMenu.width }}
              className={`fixed z-[1000] overflow-hidden rounded-xl py-1 shadow-xl ring-1 bg-white ring-black/10 dark:bg-[#202124] dark:ring-white/10`}>
              <button type="button" data-testid="kb-add-files" onClick={() => chooseAdd('files')} className={`w-full h-9 px-3 flex items-center gap-2 text-left text-[14px] text-[#1F1F1F] hover:bg-[#F1F3F4] dark:text-[#E3E3E3] dark:hover:bg-[#303134]`}><FileText size={15} /><span>{t.kbAddFiles}</span></button>
              <button type="button" data-testid="kb-add-folder" onClick={() => chooseAdd('folders')} disabled={!folderPickerAvailable} className={`w-full h-9 px-3 flex items-center gap-2 text-left text-[14px] ${folderPickerAvailable ? 'text-[#1F1F1F] hover:bg-[#F1F3F4] dark:text-[#E3E3E3] dark:hover:bg-[#303134]' : 'opacity-40 cursor-default'}`}><FolderOpen size={15} /><span>{t.kbAddFolder}</span></button>
            </div>, document.body)}
        </div>
      );
    };



// Document header for the Output card's iframe preview (single module-level implementation): uniformly hides scrollbars and disables animations;
// office documents (white background, light typography) additionally pin the background and text color to avoid rendering glitches in dark theme.
const outputPreviewDoc = (html, office) => '<style>html,body{overflow:hidden!important;'
  + (office ? 'background:#fff!important;margin:0;color:#111!important;' : '')
  + '}*{animation-duration:.001s!important;scrollbar-width:none!important;}*::-webkit-scrollbar{display:none!important;}</style>' + (html || '');

export { KnowledgeView };
